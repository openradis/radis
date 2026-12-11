//! Tower integration for the RADIS delivery contract.
//!
//! `radis-tower` is the glue between [`radis_core::DeliveryPolicy`] — the
//! typed vocabulary an application uses to declare how a response may be
//! cached, grouped, and invalidated — and the wire: [`radis_http`] knows how
//! to turn a policy into headers, but something has to call it exactly once,
//! after a handler has finished building its response. That something is
//! this crate.
//!
//! An `invalidates()` declaration emits the piggyback signal; consumers apply
//! it only on responses to unsafe requests (such as `POST`), regardless of
//! response status. They ignore it on safe-method responses, including `GET`
//! and `HEAD`. The layer does not change method semantics; use out-of-band
//! invalidation for mutations that do not traverse the consumer.
//!
//! # Mechanism
//!
//! A handler attaches a [`DeliveryPolicy`](radis_core::DeliveryPolicy) to its
//! response as a *type-map extension* — nothing more than
//! `response.extensions_mut().insert(policy)`. [`RadisLayer`] wraps the rest
//! of your [`tower::Service`] stack; the [`RadisService`] it produces lets
//! every request through to your handler untouched, then — once a response
//! comes back — reads the `DeliveryPolicy` extension (if any), calls
//! [`radis_http::emit`], and transactionally replaces the complete RADIS
//! header set with the policy it describes:
//!
//! ```text
//! request ──▶ inner service (your router / handlers)
//!                    │
//!                    ▼
//!             Response { ext: DeliveryPolicy, .. }
//!                    │
//!            RadisService (from RadisLayer)
//!                    │  1. emit policy into a scratch header map
//!                    │  2. replace all RADIS-owned headers atomically
//!                    │  3. remove DeliveryPolicy from extensions
//!                    ▼
//!             Response { headers: Cache-Control, Cache-Groups, .. }
//! ```
//!
//! A policy declaration is authoritative: the layer first removes any
//! pre-existing `Cache-Control`, `CDN-Cache-Control`, `Cache-Groups`,
//! `Cache-Group-Invalidation`, `Cache-Tag`, `Surrogate-Key`, and `xkey`
//! fields, including compatibility fields not enabled on this particular
//! layer, then installs exactly the fields the policy emits. The replacement
//! is prepared on a clone and uses fallible header insertion, so a response
//! at [`http::HeaderMap`]'s capacity cannot panic or expose a partial policy.
//! If the complete replacement does not fit, the original headers and
//! `DeliveryPolicy` extension are preserved unchanged.
//!
//! Handlers can insert the extension by hand, or reach for [`Delivery<T>`]
//! as sugar: `Delivery::new(body).cache(policy).group(g)` builds the same
//! [`DeliveryPolicy`](radis_core::DeliveryPolicy) a handler would build
//! itself, and — under the `axum` feature — its `IntoResponse` impl inserts
//! it into the response extensions for you. Either way, headers are only
//! ever written by [`RadisLayer`]; **a `Delivery<T>` response served without
//! `RadisLayer` in the stack carries no RADIS headers at all** — see
//! [`Delivery`]'s docs.
//!
//! # Framework support
//!
//! The core of this crate (the layer, the service, `Delivery<T>`'s
//! constructors and builders) is framework-neutral: it only depends on
//! [`http`] and [`tower`]. Enable the `axum` feature for the
//! `IntoResponse` impl on [`Delivery<T>`].
//!
//! # Example
//!
//! ```
//! use http::{Request, Response};
//! use radis_core::{CachePolicy, DeliveryPolicy, seconds};
//! use radis_tower::RadisLayer;
//! use std::convert::Infallible;
//! use tower::{Layer, Service, ServiceExt, service_fn};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! // A handler that declares a policy by hand (no `Delivery<T>` needed).
//! let handler = service_fn(|_req: Request<()>| async {
//!     let mut res = Response::new("hello");
//!     let policy = DeliveryPolicy::new(CachePolicy::public().browser_ttl(seconds(30)))
//!         .group("article:9281");
//!     res.extensions_mut().insert(policy);
//!     Ok::<_, Infallible>(res)
//! });
//!
//! let mut service = RadisLayer::new().layer(handler);
//! let res = service.ready().await.unwrap().call(Request::new(())).await.unwrap();
//!
//! assert_eq!(res.headers()["cache-control"], "public, max-age=30");
//! assert_eq!(res.headers()["cache-groups"], "\"article:9281\"");
//! # }
//! ```

#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod delivery;
mod layer;

pub use delivery::Delivery;
pub use layer::{RadisLayer, RadisService};
