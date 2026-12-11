//! Vendor compatibility header emission (spec §3.3.5): additive,
//! emission-only spellings for CDNs that predate RFC 9875.
//!
//! # Two APIs, two jobs
//!
//! [`vendor_value`] (via [`emit`](crate::emit)) is **best-effort**: given a
//! group list, it builds the best header value it can and silently skips
//! any group name it cannot carry. That is the right behavior for a
//! producer at request time — a response should still ship with whatever
//! vendor tags *are* representable rather than failing to emit anything —
//! but "silently skips" is exactly the failure mode that makes a dropped
//! dependency dangerous: nothing about the response tells the operator
//! that a purge for that group will no longer reach it at this vendor.
//!
//! [`Compatibility::check`] is the other half: a **strict**, offline
//! question — "if I hand this exact group list to this exact vendor
//! profile, what happens to each name, byte-for-byte, at that vendor?" —
//! answered as data, not as a header. It never mutates or fails a request;
//! it exists to be called in a test or a CI step, on the same group lists
//! an application feeds to `emit`, so that what `emit` would have skipped
//! shows up as a build failure instead of a quietly-incomplete purge graph
//! discovered in production. See its docs for a worked example.

use std::fmt;

use radis_core::Group;

/// A vendor's group-tagging header, requested explicitly via the `compat`
/// parameter to [`emit`](crate::emit).
///
/// Per spec §3.3.5 rule 1, none of these are ever emitted implicitly — only
/// when a caller names the profile it wants. Emission is additive: the
/// vendor header is built from the same group list as `Cache-Groups` and
/// carries no information `Cache-Groups` doesn't already carry, just in a
/// vendor-recognized spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Compatibility {
    /// Cloudflare's `Cache-Tag` header: values are comma-joined with no
    /// surrounding space (e.g. `a,b,c`).
    ///
    /// Cloudflare's own documentation states two constraints this
    /// implementation enforces beyond the comma separator itself: "Spaces
    /// are not allowed in cache-tags" (so a space makes a name
    /// unrepresentable here even when it contains no comma — see
    /// [`Compatibility::check`]), and "Case is not sensitive. For example,
    /// `Tag1` and `tag1` are considered the same" (so two RADIS groups
    /// that differ only in case are one identity at Cloudflare. The strict
    /// compatibility profile therefore requires a canonical lowercase
    /// namespace — see [`NotPortableReason::CloudflareNamespaceMustBeLowercase`].
    /// Cloudflare also documents an aggregate `Cache-Tag` value limit of
    /// 16 KB.
    CloudflareCacheTag,
    /// Fastly's `Surrogate-Key` header: values are space-joined (e.g.
    /// `a b c`).
    ///
    /// Fastly documents a 1024-byte limit per key and a 16,384-byte limit
    /// on the aggregate header value, and states the overflow behavior
    /// explicitly: "the key currently being parsed and all keys following
    /// it within the same header will be ignored." `radis-http` does not
    /// enforce either limit in [`emit`](crate::emit) itself — RFC 9875's
    /// compliance floor (32 groups, 32 bytes each) is far below both — but
    /// [`Compatibility::check`] surfaces them so a caller can see an
    /// overflow before Fastly silently truncates it.
    FastlySurrogateKey,
    /// Varnish's `xkey` header: values are space-joined (e.g. `a b c`).
    ///
    /// The official xkey module documents both spaces and commas as accepted
    /// separators. This emitter chooses spaces, but a comma inside one RADIS
    /// group is equally unrepresentable because Varnish would split it into
    /// two keys. Unlike Cloudflare and Fastly, no aggregate or per-key size
    /// limit is documented, so [`Compatibility::check`] never reports one.
    VarnishXkey,
}

impl Compatibility {
    /// The wire name of the header this compatibility profile emits.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_http::Compatibility;
    ///
    /// assert_eq!(Compatibility::CloudflareCacheTag.header_name(), "Cache-Tag");
    /// assert_eq!(Compatibility::FastlySurrogateKey.header_name(), "Surrogate-Key");
    /// assert_eq!(Compatibility::VarnishXkey.header_name(), "xkey");
    /// ```
    #[must_use]
    pub fn header_name(self) -> &'static str {
        match self {
            Self::CloudflareCacheTag => "Cache-Tag",
            Self::FastlySurrogateKey => "Surrogate-Key",
            Self::VarnishXkey => "xkey",
        }
    }

    /// The separator this vendor's header joins group names with.
    fn separator(self) -> char {
        match self {
            Self::CloudflareCacheTag => ',',
            Self::FastlySurrogateKey | Self::VarnishXkey => ' ',
        }
    }

    /// Why `name` cannot be carried in this vendor's header at all, or
    /// `None` if it can.
    ///
    /// This is the one rule both [`vendor_value`] (silently, per name) and
    /// [`Compatibility::check`] (as reported data) apply — the defect this
    /// module fixes was `vendor_value` checking only the separator
    /// character, which is spec §3.3.5 rule 3's literal text but is not
    /// Cloudflare's actual documented constraint: Cloudflare forbids a
    /// space in a `Cache-Tag` value independent of the header's comma
    /// separator, so a name like `"a b"` is unrepresentable there even
    /// though it contains no comma.
    fn unrepresentable_reason(self, name: &str) -> Option<UnrepresentableReason> {
        let separator = self.separator();
        if name.contains(separator) {
            return Some(UnrepresentableReason::ContainsSeparator { separator });
        }
        if matches!(self, Self::VarnishXkey) && name.contains(',') {
            return Some(UnrepresentableReason::ContainsSeparator { separator: ',' });
        }
        if matches!(self, Self::CloudflareCacheTag) && name.contains(' ') {
            return Some(UnrepresentableReason::CloudflareForbidsSpace);
        }
        None
    }

    /// This vendor's documented limit on the aggregate header value, in
    /// bytes, or `None` if none is documented (Varnish `xkey`).
    fn aggregate_limit_bytes(self) -> Option<usize> {
        match self {
            // "the aggregate Cache-Tag HTTP header cannot exceed 16 KB
            // after the header field name" (Cloudflare docs).
            Self::CloudflareCacheTag => Some(16 * 1024),
            // "the total length of the Surrogate-Key header may not
            // exceed 16,384 bytes" (Fastly docs).
            Self::FastlySurrogateKey => Some(16_384),
            Self::VarnishXkey => None,
        }
    }

    /// This vendor's documented limit on a single key's byte length, or
    /// `None` if none is documented. Cloudflare's 1,024-character per-tag
    /// figure is explicitly scoped to API purge calls in its docs, not to
    /// `Cache-Tag` header emission, so it is deliberately not modeled
    /// here.
    fn per_key_limit_bytes(self) -> Option<usize> {
        match self {
            // "Individual keys are limited to 1024 bytes in length"
            // (Fastly docs).
            Self::FastlySurrogateKey => Some(1024),
            Self::CloudflareCacheTag | Self::VarnishXkey => None,
        }
    }

    /// Whether this vendor documents what happens to keys *after* an
    /// overflow point is reached, so [`Compatibility::check`] can name
    /// which groups would actually be dropped, not just that a limit is
    /// exceeded. Only Fastly's docs state this ("...and all keys following
    /// it within the same header will be ignored"); Cloudflare documents a
    /// limit but not this behavior, so this implementation does not guess
    /// at it.
    fn overflow_truncation_documented(self) -> bool {
        matches!(self, Self::FastlySurrogateKey)
    }

    /// Strictly check whether `groups` can be faithfully represented in
    /// this vendor's header syntax and namespace — the API to put in CI,
    /// as opposed to [`emit`](crate::emit), which is best-effort at
    /// request time and silently skips what it cannot carry. See the
    /// module docs for the relationship between the two.
    ///
    /// The returned [`VendorCompatibilityReport`] answers, per group,
    /// whether it is [`Representability::Representable`],
    /// [`Representability::Unrepresentable`] (cannot be carried in this
    /// vendor's syntax at all — it would be skipped by `emit`, same as
    /// today), or [`Representability::NotPortable`] (carried, but its
    /// identity does not survive the vendor's namespace — today, only
    /// Cloudflare's documented case-insensitivity, handled by requiring
    /// every name in the portable namespace to be lowercase). It also reports the
    /// vendor's documented size limits against the value `emit` would
    /// actually produce, so an overflow is visible before the vendor
    /// silently truncates it.
    ///
    /// This never fails and never panics: an application wires it into CI
    /// by asserting on the result, not by handling an `Err`.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_core::Group;
    /// use radis_http::Compatibility;
    ///
    /// let groups = [Group::new("a b").unwrap(), Group::new("c").unwrap()];
    /// let report = Compatibility::CloudflareCacheTag.check(&groups);
    ///
    /// // "a b" contains a space, which Cloudflare forbids regardless of
    /// // Cache-Tag's comma separator — `emit` would silently drop it;
    /// // `check` says so instead.
    /// assert!(!report.is_fully_compatible());
    /// ```
    ///
    /// Wired into a CI step, this turns a silent purge-graph gap into a
    /// build failure instead of a production surprise:
    ///
    /// ```no_run
    /// # use radis_core::Group;
    /// # use radis_http::Compatibility;
    /// # let groups: Vec<Group> = vec![];
    /// let report = Compatibility::CloudflareCacheTag.check(&groups);
    /// assert!(
    ///     report.is_fully_compatible(),
    ///     "group list is not fully representable for Cloudflare Cache-Tag: {report:?}"
    /// );
    /// ```
    #[must_use]
    pub fn check(self, groups: &[Group]) -> VendorCompatibilityReport {
        let mut statuses: Vec<Representability> = groups
            .iter()
            .map(|g| match self.unrepresentable_reason(g.as_str()) {
                Some(reason) => Representability::Unrepresentable { reason },
                None => Representability::Representable,
            })
            .collect();

        // Namespace-level invariant, enforceable one response at a time:
        // Cloudflare is case-insensitive while RADIS is case-sensitive, so
        // a portable application namespace is canonical lowercase. This
        // catches Product:42 even if product:42 appears on another response
        // months later; a per-slice collision scan cannot.
        if matches!(self, Self::CloudflareCacheTag) {
            for (index, group) in groups.iter().enumerate() {
                if matches!(statuses[index], Representability::Representable)
                    && group.as_str().bytes().any(|byte| byte.is_ascii_uppercase())
                {
                    statuses[index] = Representability::NotPortable {
                        reason: NotPortableReason::CloudflareNamespaceMustBeLowercase,
                    };
                }
            }
        }

        let groups: Vec<GroupCompatibility> = groups
            .iter()
            .cloned()
            .zip(statuses)
            .map(|(group, status)| GroupCompatibility { group, status })
            .collect();

        let size = self.size_report(&groups);

        VendorCompatibilityReport {
            compat: self,
            groups,
            size,
        }
    }

    /// The size half of [`Compatibility::check`]'s report: computed over
    /// exactly the groups `emit` would carry (everything except
    /// [`Representability::Unrepresentable`] — a name `emit` already drops
    /// cannot contribute bytes to the header it never appears in).
    fn size_report(self, groups: &[GroupCompatibility]) -> SizeReport {
        let carried: Vec<&Group> = groups
            .iter()
            .filter(|gc| !matches!(gc.status, Representability::Unrepresentable { .. }))
            .map(|gc| &gc.group)
            .collect();

        let aggregate_limit_bytes = self.aggregate_limit_bytes();
        let per_key_limit_bytes = self.per_key_limit_bytes();

        let aggregate_len_bytes: usize = carried
            .iter()
            .enumerate()
            .map(|(i, g)| g.as_str().len() + usize::from(i > 0))
            .sum();
        let aggregate_exceeded =
            aggregate_limit_bytes.is_some_and(|limit| aggregate_len_bytes > limit);

        let oversized_groups: Vec<Group> = match per_key_limit_bytes {
            Some(limit) => carried
                .iter()
                .filter(|g| g.as_str().len() > limit)
                .map(|g| (*g).clone())
                .collect(),
            None => Vec::new(),
        };

        // Only simulated for vendors whose docs state what happens after
        // the overflow point (today: Fastly). Parses in declaration order,
        // exactly as the vendor's own docs describe: the key that first
        // crosses either limit, and everything after it, is dropped.
        let vendor_would_truncate: Vec<Group> = if self.overflow_truncation_documented() {
            let mut used = 0usize;
            let mut truncate_from: Option<usize> = None;
            for (i, g) in carried.iter().enumerate() {
                let name_len = g.as_str().len();
                let key_oversized = per_key_limit_bytes.is_some_and(|limit| name_len > limit);
                let addition = name_len + usize::from(i > 0);
                let aggregate_oversized =
                    aggregate_limit_bytes.is_some_and(|limit| used + addition > limit);
                if key_oversized || aggregate_oversized {
                    truncate_from = Some(i);
                    break;
                }
                used += addition;
            }
            match truncate_from {
                Some(i) => carried[i..].iter().map(|g| (*g).clone()).collect(),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };

        SizeReport {
            aggregate_len_bytes,
            aggregate_limit_bytes,
            aggregate_exceeded,
            per_key_limit_bytes,
            oversized_groups,
            vendor_would_truncate,
        }
    }
}

/// Why a group name cannot be carried in a vendor header **at all** —
/// [`Representability::Unrepresentable`]'s payload, and the same rule
/// `vendor_value` applies silently when it skips a name for
/// [`emit`](crate::emit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UnrepresentableReason {
    /// The name contains this vendor's join separator. None of these
    /// headers has an escaping or quoting mechanism, so a separator inside
    /// a name is indistinguishable from the boundary between two names.
    ContainsSeparator {
        /// The separator character found in the name.
        separator: char,
    },
    /// Cloudflare-specific: "Spaces are not allowed in cache-tags" per
    /// Cloudflare's `Cache-Tag` documentation, independent of the header's
    /// `,` separator — so this fires even for a name with no comma.
    CloudflareForbidsSpace,
}

impl fmt::Display for UnrepresentableReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContainsSeparator { separator } => write!(
                f,
                "contains this vendor's separator character {separator:?}, \
                 which this header has no way to escape"
            ),
            Self::CloudflareForbidsSpace => write!(
                f,
                "contains a space, which Cloudflare's Cache-Tag documentation \
                 forbids regardless of separator"
            ),
        }
    }
}

/// Why a group name is carried into a vendor header but its identity does
/// not survive the vendor's namespace — [`Representability::NotPortable`]'s
/// payload.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum NotPortableReason {
    /// Cloudflare compares cache tags case-insensitively while RADIS group
    /// names are case-sensitive. A Cloudflare-portable application
    /// namespace is therefore canonical lowercase; an uppercase ASCII
    /// letter would permit a colliding group on another response even when
    /// no collision is visible in this one call.
    CloudflareNamespaceMustBeLowercase,
}

impl fmt::Display for NotPortableReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CloudflareNamespaceMustBeLowercase => write!(
                f,
                "Cloudflare's case-insensitive namespace is portable only when the complete application group namespace is canonical lowercase"
            ),
        }
    }
}

/// One group's outcome under [`Compatibility::check`]: whether it reaches
/// this vendor's header meaning what RADIS meant.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Representability {
    /// The tag reaches the vendor meaning exactly what RADIS meant: no
    /// syntax collision on emission, no identity collision in the vendor's
    /// namespace.
    Representable,
    /// The name cannot be carried in this vendor's header syntax at all.
    /// [`emit`](crate::emit) skips it for this header (still emitting it in
    /// `Cache-Groups`, and in any other requested vendor header that can
    /// carry it), exactly as spec §3.3.5 rule 3 requires.
    Unrepresentable {
        /// Why.
        reason: UnrepresentableReason,
    },
    /// The name is carried on the wire, but two or more distinct RADIS
    /// groups collapse to one identity in the vendor's namespace.
    NotPortable {
        /// Why.
        reason: NotPortableReason,
    },
}

/// One group name from a [`Compatibility::check`] call, paired with its
/// [`Representability`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GroupCompatibility {
    /// The group name checked.
    pub group: Group,
    /// Whether it survives emission into this vendor's header.
    pub status: Representability,
}

/// The size half of a [`VendorCompatibilityReport`]: this vendor's
/// documented limits, checked against the value [`emit`](crate::emit)
/// would actually produce for the checked group list.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SizeReport {
    /// Byte length of the header value `emit` would produce: every
    /// [`Representability::Representable`] and
    /// [`Representability::NotPortable`] group, joined by this vendor's
    /// separator, in declaration order. (`Unrepresentable` groups are
    /// never emitted, so they contribute nothing.)
    pub aggregate_len_bytes: usize,
    /// This vendor's documented aggregate limit, in bytes, or `None` if it
    /// documents none (Varnish `xkey`).
    pub aggregate_limit_bytes: Option<usize>,
    /// `true` when `aggregate_len_bytes` exceeds `aggregate_limit_bytes`.
    /// Always `false` when there is no documented limit.
    pub aggregate_exceeded: bool,
    /// This vendor's documented per-key limit, in bytes, or `None` if it
    /// documents none (Cloudflare's 1,024-character figure is scoped to
    /// API purge calls, not header emission, so it is not modeled as a
    /// per-key limit here; Varnish documents no limit at all).
    pub per_key_limit_bytes: Option<usize>,
    /// Carried groups whose own byte length exceeds `per_key_limit_bytes`.
    /// Always empty when there is no documented per-key limit. Also always
    /// empty in practice today for Fastly: `radis_core::Group::MAX_LEN`
    /// (256 bytes) is well under Fastly's documented 1024-byte per-key
    /// limit, so no value that can become a `Group` can trigger this. The
    /// field is kept (rather than omitted) so this check does not silently
    /// go stale if `Group::MAX_LEN` is ever raised above 1024.
    pub oversized_groups: Vec<Group>,
    /// Carried groups that this vendor's own documented overflow behavior
    /// would silently drop: the first group (in declaration order) whose
    /// inclusion crosses either limit, and every group after it. Only
    /// populated for a vendor whose docs state this behavior — today,
    /// Fastly's "the key currently being parsed and all keys following it
    /// within the same header will be ignored." Cloudflare documents a
    /// limit but not this drop-the-rest behavior, so this is always empty
    /// for [`Compatibility::CloudflareCacheTag`] even when
    /// `aggregate_exceeded` is `true`; likewise always empty for
    /// [`Compatibility::VarnishXkey`], which documents no limit.
    pub vendor_would_truncate: Vec<Group>,
}

/// The result of [`Compatibility::check`]: a strict, per-group and
/// aggregate answer to "can this group list be faithfully represented for
/// this vendor?" — see that method's docs for the full contract and a
/// worked CI example.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct VendorCompatibilityReport {
    /// The vendor profile this report was computed for.
    pub compat: Compatibility,
    /// Every checked group, in the order it was given, with its outcome.
    pub groups: Vec<GroupCompatibility>,
    /// This vendor's documented size limits, checked against the value
    /// `emit` would actually produce.
    pub size: SizeReport,
}

impl VendorCompatibilityReport {
    /// Every group whose name this vendor cannot carry at all, paired
    /// with the reason.
    ///
    /// Exists because the per-group detail is the actionable half of a
    /// report: a caller that has to reject or skip something needs to say
    /// *which* name and *why*, and reconstructing that by re-walking
    /// [`groups`](Self::groups) is work every caller would otherwise
    /// repeat. `is_fully_compatible` answers "should CI fail"; this
    /// answers "what do I tell the person who has to fix it".
    #[must_use]
    pub fn unrepresentable(&self) -> Vec<(&Group, UnrepresentableReason)> {
        self.groups
            .iter()
            .filter_map(|g| match g.status {
                Representability::Unrepresentable { reason } => Some((&g.group, reason)),
                _ => None,
            })
            .collect()
    }

    /// `true` when every group is [`Representability::Representable`] and
    /// no documented size limit is exceeded — i.e. `emit` and this
    /// vendor's own documented semantics agree completely on this exact
    /// group list, with nothing silently dropped, merged, or truncated on
    /// either side.
    ///
    /// This is the one assertion a CI step needs:
    /// `assert!(report.is_fully_compatible())`.
    #[must_use]
    pub fn is_fully_compatible(&self) -> bool {
        self.groups
            .iter()
            .all(|g| matches!(g.status, Representability::Representable))
            && !self.size.aggregate_exceeded
            && self.size.oversized_groups.is_empty()
    }
}

/// Build this vendor header's value for `groups`, or `None` if it would be
/// empty (spec §3.3.5 rules 2, 4).
///
/// A group name whose separator or vendor-specific syntax rule is violated
/// cannot be represented unambiguously — none of these headers has a
/// quoting mechanism — and is skipped for *this* header only (rule 3): it
/// still appears, correctly quoted, in `Cache-Groups`, and in any other
/// requested vendor header that can carry it. Member order matches
/// declaration order (rule 5).
///
/// This is deliberately best-effort and infallible — see the module docs.
/// [`Compatibility::check`] is how a caller finds out, ahead of time,
/// exactly what this function would have skipped and why.
pub(crate) fn vendor_value(compat: Compatibility, groups: &[Group]) -> Option<String> {
    let sep = compat.separator();
    let mut out = String::new();
    let mut any = false;
    for g in groups {
        let s = g.as_str();
        if compat.unrepresentable_reason(s).is_some() {
            continue;
        }
        if any {
            out.push(sep);
        }
        out.push_str(s);
        any = true;
    }
    any.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(s: &str) -> Group {
        Group::new(s).unwrap()
    }

    /// `n` distinct, maximum-length (256-byte) group names — for exercising
    /// aggregate size limits without exceeding `Group::MAX_LEN` on any
    /// single one of them (a single group can be at most 256 bytes, well
    /// under Fastly's 1024-byte per-key limit, so aggregate limits have to
    /// be crossed by count, not by one oversized name).
    fn filler_groups(n: usize) -> Vec<Group> {
        (0..n)
            .map(|i| g(&format!("{i:06}{}", "x".repeat(Group::MAX_LEN - 6))))
            .collect()
    }

    #[test]
    fn cloudflare_joins_with_comma() {
        let groups = [g("a"), g("b")];
        assert_eq!(
            vendor_value(Compatibility::CloudflareCacheTag, &groups).as_deref(),
            Some("a,b")
        );
    }

    #[test]
    fn fastly_and_varnish_join_with_space() {
        let groups = [g("a"), g("b")];
        assert_eq!(
            vendor_value(Compatibility::FastlySurrogateKey, &groups).as_deref(),
            Some("a b")
        );
        assert_eq!(
            vendor_value(Compatibility::VarnishXkey, &groups).as_deref(),
            Some("a b")
        );
    }

    #[test]
    fn empty_group_list_yields_none() {
        assert_eq!(vendor_value(Compatibility::CloudflareCacheTag, &[]), None);
    }

    #[test]
    fn name_containing_separator_is_skipped_for_that_vendor_only() {
        let groups = [g("a,b"), g("c")];
        assert_eq!(
            vendor_value(Compatibility::CloudflareCacheTag, &groups).as_deref(),
            Some("c"),
            "comma-bearing name must be skipped for Cache-Tag"
        );
        assert_eq!(
            vendor_value(Compatibility::FastlySurrogateKey, &groups).as_deref(),
            Some("a,b c"),
            "comma-bearing name is fine for space-separated Surrogate-Key"
        );
        assert_eq!(
            vendor_value(Compatibility::VarnishXkey, &groups).as_deref(),
            Some("c"),
            "xkey also treats commas as separators even though this emitter joins with spaces"
        );

        let report = Compatibility::VarnishXkey.check(&groups);
        assert_eq!(
            report.groups[0].status,
            Representability::Unrepresentable {
                reason: UnrepresentableReason::ContainsSeparator { separator: ',' }
            }
        );
    }

    #[test]
    fn all_members_skipped_yields_none_not_empty_header() {
        let groups = [g("a,b"), g("c,d")];
        assert_eq!(
            vendor_value(Compatibility::CloudflareCacheTag, &groups),
            None
        );
    }

    #[test]
    fn header_names_are_stable() {
        assert_eq!(Compatibility::CloudflareCacheTag.header_name(), "Cache-Tag");
        assert_eq!(
            Compatibility::FastlySurrogateKey.header_name(),
            "Surrogate-Key"
        );
        assert_eq!(Compatibility::VarnishXkey.header_name(), "xkey");
    }

    // ---- The defect this module fixes ------------------------------------

    #[test]
    fn the_report_names_which_group_failed_and_why() {
        // The actionable half of a report. `is_fully_compatible` answers
        // "should CI fail"; this answers "what do I tell the person who has
        // to fix it". It was unreachable outside this crate until the
        // report types were exported — found by the first external caller
        // that tried to use it, which is exactly the gap an API this small
        // is supposed to have surfaced in review and did not.
        let groups = [g("ok:1"), g("has space"), g("ok:2")];
        let report = Compatibility::CloudflareCacheTag.check(&groups);
        assert!(!report.is_fully_compatible());

        let bad = report.unrepresentable();
        assert_eq!(bad.len(), 1, "exactly one name is unrepresentable");
        assert_eq!(bad[0].0.as_str(), "has space");

        // And a fully representable list names nothing.
        let clean = [g("ok:1"), g("ok:2")];
        assert!(
            Compatibility::CloudflareCacheTag
                .check(&clean)
                .unrepresentable()
                .is_empty()
        );
    }

    #[test]
    fn a_space_is_unrepresentable_for_cloudflare_cache_tag_even_without_a_comma() {
        // This is the regression test for the fixed defect: Cache-Tag's
        // separator is the comma, but Cloudflare's own docs forbid a space
        // in a Cache-Tag value regardless of separator ("Spaces are not
        // allowed in cache-tags"). A name with a space and no comma used to
        // be treated as representable (it contains no comma) and emitted
        // verbatim; it must now be skipped, same as a comma-bearing name.
        let groups = [g("a b"), g("c")];
        assert_eq!(
            vendor_value(Compatibility::CloudflareCacheTag, &groups).as_deref(),
            Some("c"),
            "a space-bearing name must be skipped for Cache-Tag even though it has no comma"
        );

        let report = Compatibility::CloudflareCacheTag.check(&groups);
        assert_eq!(
            report.groups[0].status,
            Representability::Unrepresentable {
                reason: UnrepresentableReason::CloudflareForbidsSpace
            }
        );
        assert_eq!(report.groups[1].status, Representability::Representable);
        assert!(!report.is_fully_compatible());
    }

    #[test]
    fn a_space_is_unrepresentable_for_fastly_and_varnish_because_it_is_their_join_separator() {
        // Fastly and Varnish are space-separated, so a space-bearing name
        // is unrepresentable there too — but for the ordinary "contains
        // the separator" reason (rule 3), not a vendor-specific ban. This
        // pins that the Cloudflare-only space rule doesn't leak into the
        // space-separated vendors' own (already-correct) handling.
        let groups = [g("a b")];
        assert_eq!(
            vendor_value(Compatibility::FastlySurrogateKey, &groups),
            None
        );
        assert_eq!(vendor_value(Compatibility::VarnishXkey, &groups), None);

        let report = Compatibility::FastlySurrogateKey.check(&groups);
        assert_eq!(
            report.groups[0].status,
            Representability::Unrepresentable {
                reason: UnrepresentableReason::ContainsSeparator { separator: ' ' }
            }
        );
    }

    // ---- Compatibility::check: representability --------------------------

    #[test]
    fn check_reports_representable_for_an_ordinary_list() {
        let groups = [g("article:42"), g("site:blog")];
        for compat in [
            Compatibility::CloudflareCacheTag,
            Compatibility::FastlySurrogateKey,
            Compatibility::VarnishXkey,
        ] {
            let report = compat.check(&groups);
            assert!(
                report.is_fully_compatible(),
                "{compat:?} should be fully compatible with an ordinary short list: {report:?}"
            );
        }
    }

    #[test]
    fn check_agrees_with_vendor_value_on_exactly_what_gets_skipped() {
        // The contract between the two APIs: every group `check` marks
        // Unrepresentable is exactly the set `vendor_value` silently
        // dropped, for every vendor, not just Cloudflare.
        let groups = [g("a,b"), g("a b"), g("plain"), g("c,d e")];
        for compat in [
            Compatibility::CloudflareCacheTag,
            Compatibility::FastlySurrogateKey,
            Compatibility::VarnishXkey,
        ] {
            let emitted = vendor_value(compat, &groups).unwrap_or_default();
            let report = compat.check(&groups);
            for gc in &report.groups {
                let carried = emitted
                    .split(compat.separator())
                    .any(|m| m == gc.group.as_str());
                let unrepresentable = matches!(gc.status, Representability::Unrepresentable { .. });
                assert_eq!(
                    carried,
                    !unrepresentable,
                    "{compat:?}: group {:?} carried={carried} unrepresentable={unrepresentable}",
                    gc.group.as_str()
                );
            }
        }
    }

    // ---- Compatibility::check: case-folding collision (Cloudflare only) --

    #[test]
    fn cloudflare_requires_lowercase_before_a_collision_can_cross_responses() {
        let groups = [g("Product:42"), g("product:42"), g("other")];
        let report = Compatibility::CloudflareCacheTag.check(&groups);
        assert_eq!(
            report.groups[0].status,
            Representability::NotPortable {
                reason: NotPortableReason::CloudflareNamespaceMustBeLowercase
            }
        );
        assert_eq!(report.groups[1].status, Representability::Representable);
        assert_eq!(report.groups[2].status, Representability::Representable);
        assert!(!report.is_fully_compatible());
    }

    #[test]
    fn cloudflare_lowercase_invariant_discriminates_across_separate_responses() {
        let first_response = Compatibility::CloudflareCacheTag.check(&[g("Product:42")]);
        let later_response = Compatibility::CloudflareCacheTag.check(&[g("product:42")]);
        assert!(!first_response.is_fully_compatible());
        assert!(later_response.is_fully_compatible());
    }

    #[test]
    fn emit_still_carries_a_case_colliding_pair_verbatim_because_it_is_best_effort() {
        // `emit` (via vendor_value) has no notion of "not portable" — it
        // only skips what it cannot represent syntactically at all. A
        // case-folding collision is a semantic fact about Cloudflare's
        // namespace, not a syntax problem, so `emit` still writes both
        // names to the wire; `check` is the only way to learn they will
        // collide once Cloudflare folds them.
        let groups = [g("Product:42"), g("product:42")];
        assert_eq!(
            vendor_value(Compatibility::CloudflareCacheTag, &groups).as_deref(),
            Some("Product:42,product:42")
        );
    }

    #[test]
    fn case_folding_collision_is_cloudflare_specific_and_not_reported_for_space_separated_vendors()
    {
        // Fastly and Varnish document no case-insensitivity; inventing a
        // collision rule for them would be a fabricated constraint, which
        // the task explicitly rules out.
        let groups = [g("Product:42"), g("product:42")];
        for compat in [
            Compatibility::FastlySurrogateKey,
            Compatibility::VarnishXkey,
        ] {
            let report = compat.check(&groups);
            assert!(
                report
                    .groups
                    .iter()
                    .all(|gc| gc.status == Representability::Representable),
                "{compat:?} must not report a case collision it doesn't document"
            );
        }
    }

    #[test]
    fn an_unrepresentable_name_cannot_also_collide_because_it_never_reaches_the_vendor() {
        // "A B" (space, unrepresentable for Cloudflare) and "a b" would
        // fold to the same key, but neither one is ever carried, so this
        // must not be reported as a collision — that would be a spurious
        // finding about a header value that doesn't contain either name.
        let groups = [g("A B"), g("a b")];
        let report = Compatibility::CloudflareCacheTag.check(&groups);
        for gc in &report.groups {
            assert!(
                matches!(gc.status, Representability::Unrepresentable { .. }),
                "expected Unrepresentable, got {:?}",
                gc.status
            );
        }
    }

    // ---- Compatibility::check: size limits --------------------------------

    #[test]
    fn cloudflare_flags_the_16kb_aggregate_limit_but_never_a_per_key_limit_or_truncation_set() {
        // 70 groups of 256 bytes each, comma-joined, comfortably clears
        // Cloudflare's 16 KB aggregate limit (256*70 + 69 separators =
        // 17,989 bytes).
        let groups = filler_groups(70);
        let report = Compatibility::CloudflareCacheTag.check(&groups);

        assert_eq!(report.size.aggregate_limit_bytes, Some(16 * 1024));
        assert!(report.size.aggregate_len_bytes > 16 * 1024);
        assert!(report.size.aggregate_exceeded);
        assert!(!report.is_fully_compatible());

        // Cloudflare's docs state the limit but not a "drop the rest"
        // behavior, and its per-tag figure is an API-purge constraint, not
        // a header-emission one — neither is modeled here.
        assert_eq!(report.size.per_key_limit_bytes, None);
        assert!(report.size.oversized_groups.is_empty());
        assert!(report.size.vendor_would_truncate.is_empty());
    }

    #[test]
    fn fastly_never_reports_an_oversized_key_because_group_max_len_is_below_fastlys_per_key_limit()
    {
        // Fastly's documented per-key limit is 1024 bytes; radis_core::Group
        // caps a group name at 256 bytes, so no value that can ever become
        // a `Group` can individually exceed it. This pins that invariant —
        // `oversized_groups` is always empty today — so a future change to
        // `Group::MAX_LEN` above 1024 doesn't silently make it meaningful
        // without a test noticing.
        const { assert!(Group::MAX_LEN <= 1024) };
        let report = Compatibility::FastlySurrogateKey.check(&[g(&"x".repeat(Group::MAX_LEN))]);
        assert_eq!(report.size.per_key_limit_bytes, Some(1024));
        assert!(report.size.oversized_groups.is_empty());
    }

    #[test]
    fn fastly_flags_aggregate_overflow_and_names_the_truncated_tail() {
        // 70 groups of 256 bytes each (see `filler_groups`). Parsed in
        // order, each group after the first costs 257 bytes on the wire
        // (256 + a separator); the 64th group is the first whose inclusion
        // crosses Fastly's 16,384-byte aggregate limit (257*64 - 1 =
        // 16,447), so Fastly's documented "ignore this key and everything
        // after it" behavior applies from there on.
        let groups = filler_groups(70);
        let report = Compatibility::FastlySurrogateKey.check(&groups);

        assert!(report.size.aggregate_exceeded);
        assert_eq!(
            report.size.vendor_would_truncate,
            groups[63..].to_vec(),
            "the 64th group (index 63) is the one whose inclusion crosses the aggregate limit"
        );
    }

    #[test]
    fn varnish_never_reports_a_size_limit_because_none_is_documented() {
        let groups = filler_groups(70);
        let report = Compatibility::VarnishXkey.check(&groups);

        assert_eq!(report.size.aggregate_limit_bytes, None);
        assert!(!report.size.aggregate_exceeded);
        assert_eq!(report.size.per_key_limit_bytes, None);
        assert!(report.size.oversized_groups.is_empty());
        assert!(report.size.vendor_would_truncate.is_empty());
        assert!(
            report.is_fully_compatible(),
            "an undocumented limit must never be invented"
        );
    }

    #[test]
    fn unrepresentable_groups_contribute_no_bytes_to_the_aggregate_size() {
        // A skipped group never reaches the wire, so it must not count
        // against a size budget it was never going to occupy.
        let groups = [g("a,b"), g("c")];
        let report = Compatibility::CloudflareCacheTag.check(&groups);
        assert_eq!(report.size.aggregate_len_bytes, 1, "only \"c\" is carried");
    }

    #[test]
    fn is_fully_compatible_is_false_for_any_single_failing_dimension() {
        // Unrepresentable alone:
        assert!(
            !Compatibility::CloudflareCacheTag
                .check(&[g("a b")])
                .is_fully_compatible()
        );
        // Not portable alone:
        assert!(
            !Compatibility::CloudflareCacheTag
                .check(&[g("A"), g("a")])
                .is_fully_compatible()
        );
        // Aggregate size alone:
        assert!(
            !Compatibility::CloudflareCacheTag
                .check(&filler_groups(70))
                .is_fully_compatible()
        );
    }
}
