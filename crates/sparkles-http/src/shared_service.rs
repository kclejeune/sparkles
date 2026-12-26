//! Middleware over a shared inner service, so that a request does not copy the whole stack.
//!
//! Axum's function middleware clones the service it wraps on every call, and so does the
//! boxed route around each layer. A clone of a boxed route copies every box below it, so
//! `n` layers applied with [`axum::Router::layer`] alone make on the order of `n²` clones
//! per request. [`over`] puts an [`Arc`] between a layer and the service it wraps. A clone
//! then stops at that layer, and the request copies each layer a constant number of times.

use axum::routing::Route;
use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context, Poll};
use tower::layer::util::Stack;
use tower::util::Oneshot;
use tower::{Layer, Service, ServiceExt};

/// `layer` around a shared inner service, for [`axum::Router::layer`]. The order of the
/// layers and what each one sees do not change.
pub(crate) fn over<L>(layer: L) -> Stack<SharedLayer, L> {
    Stack::new(SharedLayer, layer)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SharedLayer;

impl Layer<Route> for SharedLayer {
    type Service = Shared<Route>;

    fn layer(&self, inner: Route) -> Self::Service {
        Shared(Arc::new(inner))
    }
}

/// A service whose clones share one inner service. Each call runs on its own copy of the
/// inner service, which it first drives to readiness, so no call holds up another.
#[derive(Debug)]
pub(crate) struct Shared<S>(Arc<S>);

impl<S> Clone for Shared<S> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<S, R> Service<R> for Shared<S>
where
    S: Service<R, Error = Infallible> + Clone,
{
    type Response = S::Response;
    type Error = Infallible;
    type Future = Oneshot<S, R>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: R) -> Self::Future {
        S::clone(&self.0).oneshot(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::middleware::{Next, from_fn};
    use axum::response::Response;
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A layer whose services count their clones.
    #[derive(Clone)]
    struct CountLayer(Arc<AtomicUsize>);

    struct Count<S>(S, Arc<AtomicUsize>);

    impl<S> Layer<S> for CountLayer {
        type Service = Count<S>;
        fn layer(&self, inner: S) -> Count<S> {
            Count(inner, self.0.clone())
        }
    }

    impl<S: Clone> Clone for Count<S> {
        fn clone(&self) -> Self {
            self.1.fetch_add(1, Ordering::Relaxed);
            Count(self.0.clone(), self.1.clone())
        }
    }

    impl<R, S: Service<R>> Service<R> for Count<S> {
        type Response = S::Response;
        type Error = S::Error;
        type Future = S::Future;
        fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
            self.0.poll_ready(cx)
        }
        fn call(&mut self, req: R) -> S::Future {
            self.0.call(req)
        }
    }

    async fn tag(tag: &'static str, req: Request, next: Next) -> Response {
        let mut resp = next.run(req).await;
        resp.headers_mut().append("order", tag.parse().unwrap());
        resp
    }

    /// Clones of the innermost layer's service in one request below `depth` layers.
    async fn clones(depth: usize) -> usize {
        let count = Arc::new(AtomicUsize::new(0));
        let mut app = axum::Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(over(CountLayer(count.clone())));
        for _ in 0..depth {
            app = app.layer(over(from_fn(|req: Request, next: Next| next.run(req))));
        }
        count.store(0, Ordering::Relaxed);
        let resp = app
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert!(resp.status().is_success());
        count.load(Ordering::Relaxed)
    }

    #[tokio::test]
    async fn clones_of_a_service_do_not_grow_with_the_layers_above_it() {
        let shallow = clones(2).await;
        assert_eq!(clones(20).await, shallow);
    }

    #[tokio::test]
    async fn layers_keep_their_order() {
        let app = axum::Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(over(from_fn(|r: Request, n: Next| tag("inner", r, n))))
            .layer(over(from_fn(|r: Request, n: Next| tag("outer", r, n))));
        let resp = app
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let order: Vec<_> = resp.headers().get_all("order").iter().collect();
        assert_eq!(order, ["inner", "outer"]);
    }
}
