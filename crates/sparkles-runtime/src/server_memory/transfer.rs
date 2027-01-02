//! Separate transport allowances. A partial upload cannot reserve a query
//! admission grant or consume the space a concurrent response needs to drain.
use super::*;
use crate::http::{ApiError, err};
use axum::body::Bytes;
use axum::http::StatusCode;
use std::io;

#[derive(Clone)]
pub struct Meter {
    used: Arc<AtomicU64>,
    released: Arc<tokio::sync::Notify>,
    limit: u64,
}

impl Meter {
    pub(crate) fn new(limit: u64) -> Self {
        Self {
            used: Default::default(),
            released: Default::default(),
            limit,
        }
    }

    pub fn reserve(&self, bytes: usize) -> io::Result<Credit> {
        let mut credit = Credit {
            meter: self.clone(),
            bytes: 0,
        };
        if bytes > 0 {
            credit.grow(bytes)?;
        }
        Ok(credit)
    }

    /// The most bytes that all credits can hold together.
    pub(crate) fn limit(&self) -> u64 {
        self.limit
    }

    pub fn charge(&self, chunk: Bytes) -> io::Result<Bytes> {
        Ok(self.reserve(chunk.len())?.attach(chunk))
    }

    fn release(&self, bytes: u64) {
        if bytes != 0 {
            self.used.fetch_sub(bytes, Ordering::Release);
            self.released.notify_waiters();
        }
    }

    /// Register before checking available space. A caller retries its
    /// reservation after waking because another producer can win the race.
    pub async fn wait_for_room(&self, bytes: usize) -> bool {
        if bytes as u64 > self.limit {
            return false;
        }
        loop {
            let mut released = std::pin::pin!(self.released.notified());
            released.as_mut().enable();
            if self.used.load(Ordering::Acquire) <= self.limit - bytes as u64 {
                return true;
            }
            released.await;
        }
    }

    pub(crate) fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }
}

pub struct Credit {
    meter: Meter,
    bytes: u64,
}

impl Credit {
    pub fn grow(&mut self, bytes: usize) -> io::Result<()> {
        let n = bytes as u64;
        self.meter
            .used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(n).filter(|sum| *sum <= self.meter.limit)
            })
            .map_err(|_| {
                io::Error::new(io::ErrorKind::OutOfMemory, "HTTP transfer memory exhausted")
            })?;
        self.bytes += n;
        Ok(())
    }

    pub fn bytes(&self) -> usize {
        self.bytes as usize
    }

    /// The most bytes that all credits of its meter can hold together.
    pub fn limit(&self) -> u64 {
        self.meter.limit
    }

    pub fn split(&mut self, bytes: usize) -> Self {
        self.bytes = self
            .bytes
            .checked_sub(bytes as u64)
            .expect("reserved before encoding");
        Self {
            meter: self.meter.clone(),
            bytes: bytes as u64,
        }
    }

    pub async fn grow_wait(&mut self, bytes: usize) -> io::Result<()> {
        while let Err(error) = self.grow(bytes) {
            if self.bytes.saturating_add(bytes as u64) > self.meter.limit {
                return Err(error);
            }
            self.meter.wait_for_room(bytes).await;
        }
        Ok(())
    }

    pub fn attach(mut self, data: Bytes) -> Bytes {
        struct Charged(Bytes, #[allow(dead_code)] Credit);
        impl AsRef<[u8]> for Charged {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }
        let unused = self
            .bytes
            .checked_sub(data.len() as u64)
            .expect("reserved before encoding");
        self.meter.release(unused);
        self.bytes -= unused;
        Bytes::from_owner(Charged(data, self))
    }
}

impl Drop for Credit {
    fn drop(&mut self) {
        self.meter.release(self.bytes);
    }
}

/// A value that holds the credit of the bytes it was read from for as long as it lives.
pub(crate) struct Charged<T> {
    value: T,
    credit: Option<Credit>,
}

impl<T> Charged<T> {
    pub(crate) fn new(value: T, credit: Credit) -> Self {
        Self {
            value,
            credit: Some(credit),
        }
    }

    /// Replace the value with what `f` makes of it, which takes over the credit.
    pub(crate) fn try_map<U, E>(self, f: impl FnOnce(T) -> Result<U, E>) -> Result<Charged<U>, E> {
        Ok(Charged {
            value: f(self.value)?,
            credit: self.credit,
        })
    }
}

/// A value that no request read, such as a bundled document, has no credit.
impl<T> From<T> for Charged<T> {
    fn from(value: T) -> Self {
        Self {
            value,
            credit: None,
        }
    }
}

impl<T> std::ops::Deref for Charged<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

pub(super) struct Transfers {
    queued: Meter,
    subscribers: Subscribers,
    decoded: Meter,
    decompress: Meter,
    response: Meter,
    /// what Bolt connections read and what their open requests keep of it
    bolt: Meter,
}

pub(super) fn class_limit_for(available: Option<u64>) -> u64 {
    (available.unwrap_or(FALLBACK_CAPACITY) / 16).clamp(4 << 20, BODY_AHEAD)
}

impl Default for Transfers {
    fn default() -> Self {
        let limit = class_limit_for(available_memory());
        Self {
            subscribers: Default::default(),
            queued: Meter::new(limit),
            decoded: Meter::new(limit),
            decompress: Meter::new(limit),
            response: Meter::new(limit),
            bolt: Meter::new(limit),
        }
    }
}

impl Transfers {
    pub(super) fn report(&self) -> J {
        json!({
            "capacityBytesPerClass": self.queued.limit,
            "queuedBodyBytes": self.queued.used(),
            "decodedBodyBytes": self.decoded.used(),
            "decompressionBytes": self.decompress.used(),
            "responseBytes": self.response.used(),
            "boltInputBytes": self.bolt.used(),
        })
    }
}

impl Admission {
    /// Blocking catalog workers cannot access the task-local ingress meter.
    pub(crate) fn decoded_meter(&self) -> &Meter {
        &self.transfers.decoded
    }

    pub fn response_meter(&self) -> Meter {
        self.transfers.response.clone()
    }

    /// The input of Bolt connections. A request keeps its input while it waits for a
    /// query grant, so its input must not come from the same pool.
    pub fn bolt_meter(&self) -> Meter {
        self.transfers.bolt.clone()
    }
}

tokio::task_local! {
    static RESPONSE: Meter;
    static INGRESS: Meter;
}

pub fn response_credit() -> Option<Credit> {
    RESPONSE
        .try_with(|meter| meter.reserve(0).expect("zero bytes"))
        .ok()
}

/// Each body owns its credit independently of the future that read it.
pub(crate) fn body_credit() -> Option<Credit> {
    INGRESS
        .try_with(|meter| meter.reserve(0).expect("zero bytes"))
        .ok()
}

pub(crate) fn retain_body(credit: &mut Option<Credit>, n: usize) -> Result<(), ApiError> {
    if let Some(credit) = credit {
        if credit.bytes.saturating_add(n as u64) > credit.meter.limit {
            return Err(err(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request exceeds the server body buffer limit",
            ));
        }
        credit
            .grow(n)
            .map_err(|_| err(StatusCode::SERVICE_UNAVAILABLE, "HTTP body buffers busy"))?;
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Decompress(pub Meter);

pub(super) async fn run(st: Arc<AppState>, mut req: Request, next: Next) -> Response {
    let meters = &st.admission.transfers;
    if req
        .headers()
        .contains_key(axum::http::header::CONTENT_ENCODING)
    {
        req.extensions_mut()
            .insert(Decompress(meters.decompress.clone()));
    }
    // The queue owns raw frames only. Handler buffers are decoded bytes
    // even for identity encoding. They never contend for the queue grant.
    let decoded = meters.decoded.clone();
    let response = meters.response.clone();
    let queue = meters.queued.clone();
    let req = if has_body(&req) {
        let idle = st.stream_idle_timeout;
        let total = st.stream_transfer_timeout;
        req.map(|body| axum::body::Body::new(TimedBody::new(body, idle, total)))
    } else {
        req
    };
    RESPONSE
        .scope(
            response,
            INGRESS.scope(decoded, super::admit_inner(st, req, next, queue)),
        )
        .await
}

struct TimedBody {
    body: axum::body::Body,
    idle: Duration,
    deadline: Option<tokio::time::Instant>,
    timer: std::pin::Pin<Box<tokio::time::Sleep>>,
}

impl TimedBody {
    fn new(body: axum::body::Body, idle: Duration, total: Option<Duration>) -> Self {
        let now = tokio::time::Instant::now();
        let deadline = total.and_then(|d| now.checked_add(d));
        let mut timed = Self {
            body,
            idle,
            deadline,
            timer: Box::pin(tokio::time::sleep(idle)),
        };
        timed.reset();
        timed
    }

    fn reset(&mut self) {
        let Some(at) = tokio::time::Instant::now().checked_add(self.idle) else {
            if let Some(deadline) = self.deadline {
                self.timer.as_mut().reset(deadline);
            }
            return;
        };
        self.timer
            .as_mut()
            .reset(self.deadline.map_or(at, |d| d.min(at)));
    }
}

impl http_body::Body for TimedBody {
    type Data = Bytes;
    type Error = axum::Error;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        use std::task::Poll;
        if self.timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Some(Err(axum::Error::new(io::Error::new(
                io::ErrorKind::TimedOut,
                "request body transfer timed out",
            )))));
        }
        let frame = std::pin::Pin::new(&mut self.body).poll_frame(cx);
        if let Poll::Ready(Some(Ok(f))) = &frame
            && f.data_ref().is_some_and(|b| !b.is_empty())
        {
            self.reset();
        }
        frame
    }
    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
}

type Subscribers = Arc<parking_lot::Mutex<std::collections::HashMap<String, usize>>>;

/// An HTTP subscriber counts across all datasets, including a subscription
/// currently being opened on a blocking thread.
pub struct Subscriber {
    counts: Subscribers,
    key: String,
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        let mut counts = self.counts.lock();
        if let Some(n) = counts.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                counts.remove(&self.key);
            }
        }
    }
}

impl Admission {
    pub fn subscribe(&self, key: String, limit: usize) -> Result<Subscriber, ApiError> {
        let counts = self.transfers.subscribers.clone();
        {
            let mut map = counts.lock();
            if map.get(&key).copied().unwrap_or(0) >= limit {
                return Err(crate::http::err_code(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too-many-live-queries",
                    "live query subscriber limit reached",
                ));
            }
            *map.entry(key.clone()).or_default() += 1;
        }
        Ok(Subscriber { counts, key })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_class_limit_uses_shared_fallback_and_scales_small_containers() {
        assert_eq!(
            class_limit_for(None),
            class_limit_for(Some(FALLBACK_CAPACITY))
        );
        assert_eq!(class_limit_for(None), 32 << 20);
        assert_eq!(class_limit_for(Some(64 << 20)), 4 << 20);
        assert_eq!(class_limit_for(Some(128 << 20)), 8 << 20);
        assert_eq!(class_limit_for(Some(256 << 20)), 16 << 20);
        assert_eq!(class_limit_for(Some(16 << 30)), BODY_AHEAD);
    }

    #[test]
    fn shared_credit_follows_sliced_frames_and_rejects_overflow() {
        let meter = Meter::new(8);
        let data = meter.reserve(8).unwrap().attach(Bytes::from_static(b"abc"));
        let tail = data.slice(1..);
        drop(data);
        assert_eq!(meter.used(), 3);
        assert!(meter.reserve(6).is_err());
        assert!(meter.reserve(usize::MAX).is_err());
        drop(tail);
        assert_eq!(meter.used(), 0);
    }

    #[tokio::test]
    async fn read_ahead_stops_at_queue_pressure_and_preserves_the_remaining_frames() {
        use axum::body::{Body, to_bytes};
        let queue = Meter::new(3);
        let frames = ["abc", "defg", "hi"].map(Ok::<_, io::Error>);
        let req = axum::extract::Request::post("/ds/update")
            .body(Body::from_stream(futures_util::stream::iter(frames)))
            .unwrap();
        let req = super::super::read_ahead(req, 100, queue.clone()).await;
        assert_eq!(queue.used(), 3);
        assert_eq!(to_bytes(req.into_body(), 100).await.unwrap(), "abcdefghi");
        assert_eq!(queue.used(), 0);
    }

    #[tokio::test]
    async fn update_larger_than_the_decoded_class_is_permanent_and_smaller_owners_keep_credit() {
        use crate::http::read_body;
        use axum::body::Body;
        let meter = Meter::new(4);
        let read = |text: &'static str| {
            INGRESS.scope(
                meter.clone(),
                read_body(Body::from(text), Some(100), "update"),
            )
        };
        assert_eq!(
            read("INSERT DATA {}").await.unwrap_err().0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let bytes = read("abcd").await.unwrap_or_else(|e| panic!("{}", e.1));
        let tail = bytes.slice(2..);
        drop(bytes);
        assert_eq!(meter.used(), 4);
        assert_eq!(
            read("a").await.unwrap_err().0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        drop(tail);
        assert_eq!(meter.used(), 0);
    }

    #[tokio::test]
    async fn disconnect_after_source_handoff_keeps_credit_until_the_worker_exits() {
        use tokio::sync::oneshot;
        let meter = Meter::new(8);
        let (ready, started) = oneshot::channel();
        let (resume, paused) = oneshot::channel();
        let (done, finished) = oneshot::channel();
        let request = tokio::spawn(INGRESS.scope(meter.clone(), async move {
            let mut budget = crate::http::BodyBudget::new(&Default::default());
            let body = crate::http::spool(axum::body::Body::from("abc"), &mut budget)
                .await
                .unwrap_or_else(|e| panic!("{}", e.1));
            tokio::task::spawn_blocking(move || {
                let source = body.into_source(oxrdfio::RdfFormat::NTriples, None, None);
                ready.send(()).unwrap();
                paused.blocking_recv().unwrap();
                drop(source);
                done.send(()).unwrap();
            })
            .await
            .unwrap();
        }));
        started.await.unwrap();
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert_eq!(meter.used(), 3);
        resume.send(()).unwrap();
        finished.await.unwrap();
        assert_eq!(meter.used(), 0);
    }
}
