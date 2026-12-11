//! [`RadisLayer`] / [`RadisService`]: the Tower half of the mechanism.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use http::{HeaderMap, HeaderName, HeaderValue, Request, Response};
use radis_core::DeliveryPolicy;
use radis_http::Compatibility;
use tower::{Layer, Service};

/// A [`tower::Layer`] that turns a [`DeliveryPolicy`] response extension
/// into RADIS delivery headers.
///
/// Build one with [`RadisLayer::new`] and, optionally, attach vendor
/// compatibility profiles with [`RadisLayer::with_compat`]:
///
/// ```
/// use radis_http::Compatibility;
/// use radis_tower::RadisLayer;
///
/// let layer = RadisLayer::new().with_compat(&[Compatibility::VarnishXkey]);
/// ```
///
/// Wrap it around any [`tower::Service`] (an Axum [`axum::Router`], or any
/// other Tower service) with [`tower::ServiceBuilder::layer`] or
/// [`tower::Layer::layer`] directly. See the crate docs for the extension
/// mechanism this layer completes.
///
/// [`axum::Router`]: https://docs.rs/axum/latest/axum/struct.Router.html
#[derive(Debug, Clone, Default)]
pub struct RadisLayer {
    compat: Arc<[Compatibility]>,
}

impl RadisLayer {
    /// A layer that emits only the standards headers (`Cache-Control`,
    /// `CDN-Cache-Control`, `Cache-Groups`, `Cache-Group-Invalidation`) —
    /// no vendor compatibility headers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            compat: Arc::from([]),
        }
    }

    /// Additionally emit the given vendor compatibility headers (`Cache-Tag`,
    /// `Surrogate-Key`, `xkey`) alongside the standards headers.
    ///
    /// Calling this more than once appends to the existing set rather than
    /// replacing it.
    ///
    /// # Examples
    ///
    /// ```
    /// use radis_http::Compatibility;
    /// use radis_tower::RadisLayer;
    ///
    /// let layer = RadisLayer::new()
    ///     .with_compat(&[Compatibility::CloudflareCacheTag, Compatibility::VarnishXkey]);
    /// ```
    #[must_use]
    pub fn with_compat(mut self, compat: &[Compatibility]) -> Self {
        let mut merged = self.compat.to_vec();
        merged.extend_from_slice(compat);
        self.compat = merged.into();
        self
    }
}

impl<S> Layer<S> for RadisLayer {
    type Service = RadisService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        RadisService {
            inner,
            compat: Arc::clone(&self.compat),
        }
    }
}

/// The [`tower::Service`] produced by [`RadisLayer`].
///
/// After the wrapped service resolves a response, `RadisService` turns any
/// [`DeliveryPolicy`] found in [`Response::extensions_mut`] into an
/// authoritative replacement for the response's complete RADIS header set.
/// That means stale standard headers and all three known compatibility group
/// headers are removed before the policy's headers are installed. See the
/// crate documentation for the full mechanism. A response with no
/// `DeliveryPolicy` extension passes through untouched.
#[derive(Debug, Clone)]
pub struct RadisService<S> {
    inner: S,
    compat: Arc<[Compatibility]>,
}

impl<S> RadisService<S> {
    /// Borrow the wrapped inner service.
    pub fn get_ref(&self) -> &S {
        &self.inner
    }

    /// Consume this service, returning the wrapped inner service.
    pub fn into_inner(self) -> S {
        self.inner
    }
}

impl<S, ReqB, ResB> Service<Request<ReqB>> for RadisService<S>
where
    S: Service<Request<ReqB>, Response = Response<ResB>>,
    S::Future: Send + 'static,
    S::Error: 'static,
    ResB: 'static,
{
    type Response = Response<ResB>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqB>) -> Self::Future {
        let compat = Arc::clone(&self.compat);
        let fut = self.inner.call(req);
        Box::pin(async move {
            let mut res = fut.await?;
            apply_policy(&mut res, &compat);
            Ok(res)
        })
    }
}

use radis_http::POLICY_HEADER_NAMES;
const CAPACITY_PROBE_HEADER: &str = "x-radis-tower-capacity-probe";

/// Apply a [`DeliveryPolicy`] extension from `res`, if present, as an
/// authoritative replacement for all RADIS-owned response headers.
///
/// Emission is delegated to [`radis_http::emit`], which is documented never
/// to panic for a validly-constructed [`DeliveryPolicy`] — every [`Group`]
/// and [`radis_core::CachePolicy`] value it reads is guaranteed printable
/// ASCII by their own constructors. That guarantee is enforced here rather
/// than trusted blindly: emission runs against a scratch [`HeaderMap`] inside
/// [`std::panic::catch_unwind`], and the layer leaves the original response
/// unchanged if it is ever violated — which would be a `radis-http` bug, not
/// an application error.
///
/// Header replacement is transactional. It is prepared against a clone of
/// the response's headers using [`HeaderMap::try_append`], then swapped into
/// place only when every emitted field fits. If emission unexpectedly panics
/// or the replacement cannot fit within [`HeaderMap`]'s capacity, the
/// response (including its `DeliveryPolicy` extension) is left unchanged.
///
/// [`Group`]: radis_core::Group
fn apply_policy<ResB>(res: &mut Response<ResB>, compat: &[Compatibility]) {
    // Take ownership while applying so the hot path does not clone every
    // group string just to preserve rollback. On any failure below, putting
    // the same value back restores the response extension without copying.
    let Some(policy) = res.extensions_mut().remove::<DeliveryPolicy>() else {
        return;
    };

    let mut scratch = HeaderMap::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        radis_http::emit(&policy, compat, &mut scratch);
    }));

    if result.is_ok() {
        // `radis_http::emit` is deliberately infallible and skips an
        // insertion if its target map is full. A normal policy emits only a
        // handful of fields, but `with_compat` is public and may contain
        // repeated profiles, so prove the scratch map still has spare
        // capacity before treating its contents as complete. A full scratch
        // map is conservatively a failed transaction: it may have dropped an
        // emitted compatibility field.
        if scratch
            .try_append(
                HeaderName::from_static(CAPACITY_PROBE_HEADER),
                HeaderValue::from_static(""),
            )
            .is_ok()
        {
            scratch.remove(CAPACITY_PROBE_HEADER);
            if let Some(headers) = headers_with_policy(res.headers(), &scratch) {
                *res.headers_mut() = headers;
                return;
            }
        }
    }

    // Transaction failed: headers were never touched, and restoring the
    // value we took above leaves the extension unchanged without cloning it.
    res.extensions_mut().insert(policy);
}

/// Build the complete post-policy header map without modifying `current`.
///
/// `None` means one of the emitted fields would exceed [`HeaderMap`]'s hard
/// entry limit. The caller can therefore preserve the entire original map
/// instead of exposing a partial policy.
fn headers_with_policy(current: &HeaderMap, emitted: &HeaderMap) -> Option<HeaderMap> {
    let mut candidate = current.clone();

    for &name in POLICY_HEADER_NAMES {
        candidate.remove(name);
    }

    for (name, value) in emitted {
        candidate.try_append(name.clone(), value.clone()).ok()?;
    }

    Some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::Request;
    use radis_core::{CachePolicy, seconds};
    use std::convert::Infallible;
    use tower::{ServiceExt, service_fn};

    fn plain_response() -> Response<String> {
        Response::new(String::from("hi"))
    }

    #[tokio::test]
    async fn emits_headers_for_policy_carrying_response() {
        let svc = service_fn(|_req: Request<()>| async {
            let mut res = plain_response();
            let policy = DeliveryPolicy::new(CachePolicy::public().browser_ttl(seconds(30)))
                .group("article:1");
            res.extensions_mut().insert(policy);
            Ok::<_, Infallible>(res)
        });

        let layer = RadisLayer::new();
        let res = layer.layer(svc).oneshot(Request::new(())).await.unwrap();

        assert_eq!(res.headers()["cache-control"], "public, max-age=30");
        assert_eq!(res.headers()["cache-groups"], "\"article:1\"");
    }

    #[tokio::test]
    async fn private_shared_override_and_revalidation_survive_the_layer() {
        let svc = service_fn(|_req: Request<()>| async {
            let mut res = plain_response();
            res.headers_mut().insert(
                "cdn-cache-control",
                HeaderValue::from_static("max-age=999, stale-if-error=999"),
            );
            res.extensions_mut().insert(DeliveryPolicy::new(
                CachePolicy::private()
                    .browser_ttl(seconds(30))
                    .shared_ttl(seconds(30))
                    .must_revalidate(),
            ));
            Ok::<_, Infallible>(res)
        });
        let res = RadisLayer::new()
            .layer(svc)
            .oneshot(Request::new(()))
            .await
            .unwrap();
        assert_eq!(
            res.headers()["cache-control"],
            "private, max-age=30, must-revalidate"
        );
        assert_eq!(
            res.headers()["cdn-cache-control"],
            "max-age=30, must-revalidate"
        );
        assert_eq!(res.headers().get_all("cdn-cache-control").iter().count(), 1);
    }

    #[tokio::test]
    async fn no_store_policy_replaces_every_stale_radis_header() {
        let svc = service_fn(|_req: Request<()>| async {
            let mut res = plain_response();
            let headers = res.headers_mut();
            headers.append(
                "cache-control",
                HeaderValue::from_static("public, max-age=86400"),
            );
            headers.append(
                "cdn-cache-control",
                HeaderValue::from_static("max-age=86400"),
            );
            headers.append(
                "cache-groups",
                HeaderValue::from_static("\"private:user:1\""),
            );
            headers.append(
                "cache-group-invalidation",
                HeaderValue::from_static("\"stale\""),
            );
            headers.append("cache-tag", HeaderValue::from_static("private:user:1"));
            headers.append("surrogate-key", HeaderValue::from_static("private:user:1"));
            headers.append("xkey", HeaderValue::from_static("private:user:1"));
            headers.append("x-unrelated", HeaderValue::from_static("preserved"));

            let policy = DeliveryPolicy::new(CachePolicy::no_store())
                .group("must-not-survive")
                .invalidates("fresh");
            res.extensions_mut().insert(policy);
            Ok::<_, Infallible>(res)
        });

        // Compatibility headers are owned by the declaration even when this
        // layer instance was not configured to emit any of them.
        let res = RadisLayer::new()
            .layer(svc)
            .oneshot(Request::new(()))
            .await
            .unwrap();

        assert_eq!(res.headers().get_all("cache-control").iter().count(), 1);
        assert_eq!(res.headers()["cache-control"], "no-store");
        assert!(!res.headers().contains_key("cdn-cache-control"));
        assert!(!res.headers().contains_key("cache-groups"));
        assert_eq!(res.headers()["cache-group-invalidation"], "\"fresh\"");
        assert!(!res.headers().contains_key("cache-tag"));
        assert!(!res.headers().contains_key("surrogate-key"));
        assert!(!res.headers().contains_key("xkey"));
        assert_eq!(res.headers()["x-unrelated"], "preserved");
    }

    #[tokio::test]
    async fn no_policy_means_no_headers_touched() {
        let svc = service_fn(|_req: Request<()>| async { Ok::<_, Infallible>(plain_response()) });

        let res = RadisLayer::new()
            .layer(svc)
            .oneshot(Request::new(()))
            .await
            .unwrap();

        assert!(res.headers().is_empty());
    }

    #[tokio::test]
    async fn compat_profiles_add_vendor_headers() {
        let svc = service_fn(|_req: Request<()>| async {
            let mut res = plain_response();
            let policy = DeliveryPolicy::new(CachePolicy::public()).group("article:1");
            res.extensions_mut().insert(policy);
            Ok::<_, Infallible>(res)
        });

        let layer = RadisLayer::new().with_compat(&[Compatibility::VarnishXkey]);
        let res = layer.layer(svc).oneshot(Request::new(())).await.unwrap();

        assert_eq!(res.headers()["xkey"], "article:1");
    }

    #[tokio::test]
    async fn with_compat_accumulates_across_calls() {
        let layer = RadisLayer::new()
            .with_compat(&[Compatibility::VarnishXkey])
            .with_compat(&[Compatibility::CloudflareCacheTag]);

        let svc = service_fn(|_req: Request<()>| async {
            let mut res = plain_response();
            let policy = DeliveryPolicy::new(CachePolicy::public()).group("a");
            res.extensions_mut().insert(policy);
            Ok::<_, Infallible>(res)
        });

        let res = layer.layer(svc).oneshot(Request::new(())).await.unwrap();
        assert!(res.headers().contains_key("xkey"));
        assert!(res.headers().contains_key("cache-tag"));
    }

    #[tokio::test]
    async fn policy_extension_is_removed_after_emission() {
        let svc = service_fn(|_req: Request<()>| async {
            let mut res = plain_response();
            let policy = DeliveryPolicy::new(CachePolicy::public());
            res.extensions_mut().insert(policy);
            Ok::<_, Infallible>(res)
        });

        let res = RadisLayer::new()
            .layer(svc)
            .oneshot(Request::new(()))
            .await
            .unwrap();

        assert!(
            res.extensions().get::<DeliveryPolicy>().is_none(),
            "the DeliveryPolicy extension must not leak past the layer"
        );
    }

    /// Fill a map to `HeaderMap`'s implementation limit without relying on
    /// that limit's numeric value, which is deliberately not an API constant.
    fn saturated_headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        for i in 0..40_000u32 {
            let name = HeaderName::from_bytes(format!("x-filler-{i}").as_bytes()).unwrap();
            if headers
                .try_append(name, HeaderValue::from_static("1"))
                .is_err()
            {
                return headers;
            }
        }
        panic!("filler loop did not reach HeaderMap's capacity");
    }

    #[tokio::test]
    async fn saturated_response_is_unchanged_instead_of_panicking() {
        let svc = service_fn(|_req: Request<()>| async {
            let mut res = plain_response();
            *res.headers_mut() = saturated_headers();
            res.extensions_mut()
                .insert(DeliveryPolicy::new(CachePolicy::public()));
            Ok::<_, Infallible>(res)
        });

        let res = RadisLayer::new()
            .layer(svc)
            .oneshot(Request::new(()))
            .await
            .unwrap();

        assert!(!res.headers().contains_key("cache-control"));
        assert!(res.headers().contains_key("x-filler-0"));
        assert!(
            res.extensions().get::<DeliveryPolicy>().is_some(),
            "a failed transaction must preserve the original response extension"
        );
    }

    #[tokio::test]
    async fn nearly_saturated_response_never_exposes_a_partial_policy() {
        let svc = service_fn(|_req: Request<()>| async {
            let mut res = plain_response();
            let mut headers = saturated_headers();
            headers.remove("x-filler-0");
            *res.headers_mut() = headers;
            res.extensions_mut()
                .insert(DeliveryPolicy::new(CachePolicy::public()).group("needs-a-second-entry"));
            Ok::<_, Infallible>(res)
        });

        let res = RadisLayer::new()
            .layer(svc)
            .oneshot(Request::new(()))
            .await
            .unwrap();

        assert!(!res.headers().contains_key("cache-control"));
        assert!(!res.headers().contains_key("cache-groups"));
        assert!(res.headers().contains_key("x-filler-1"));
        assert!(
            res.extensions().get::<DeliveryPolicy>().is_some(),
            "a failed transaction must preserve the original response extension"
        );
    }
}
