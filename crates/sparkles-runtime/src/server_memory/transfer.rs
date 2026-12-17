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
    limit: u64,
}

impl Meter {
    fn new(limit: u64) -> Self {
        Self {
            used: Default::default(),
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

    pub fn charge(&self, chunk: Bytes) -> io::Result<Bytes> {
        Ok(self.reserve(chunk.len())?.attach(chunk))
    }

    fn used(&self) -> u64 {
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
        self.meter.used.fetch_sub(unused, Ordering::Relaxed);
        self.bytes -= unused;
        Bytes::from_owner(Charged(data, self))
    }
}

impl Drop for Credit {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.meter.used.fetch_sub(self.bytes, Ordering::Relaxed);
        }
    }
}

pub(super) struct Transfers {
    queued: Meter,
    subscribers: Subscribers,
    decoded: Meter,
    decompress: Meter,
    response: Meter,
}

impl Default for Transfers {
    fn default() -> Self {
        let limit = (available_memory().unwrap_or(4 << 30) / 16).clamp(16 << 20, BODY_AHEAD);
        Self {
            subscribers: Default::default(),
            queued: Meter::new(limit),
            decoded: Meter::new(limit),
            decompress: Meter::new(limit),
            response: Meter::new(limit),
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
        })
    }
}

impl Admission {
    pub fn response_meter(&self) -> Meter {
        self.transfers.response.clone()
    }
}

tokio::task_local! {
    static RESPONSE: Meter;
    static INGRESS: parking_lot::Mutex<Credit>;
}

pub fn response_meter() -> Option<Meter> {
    RESPONSE.try_with(Clone::clone).ok()
}

/// A complete query result retains its allowance until the last transport
/// slice is dropped, just like a chunk of a streaming result.
pub fn whole(body: Vec<u8>) -> Result<Bytes, ApiError> {
    let bytes = Bytes::from(body);
    match response_meter() {
        Some(meter) => meter.charge(bytes).map_err(|_| busy()),
        None => Ok(bytes),
    }
}

fn busy() -> ApiError {
    err(
        StatusCode::SERVICE_UNAVAILABLE,
        "HTTP transfer memory exhausted",
    )
}

pub(crate) fn retain_body(n: usize) -> Result<(), ApiError> {
    INGRESS
        .try_with(|credit| credit.lock().grow(n).map_err(|_| busy()))
        .unwrap_or(Ok(()))
}

pub(crate) fn spooled() {
    let _ = INGRESS.try_with(|credit| {
        let mut held = credit.lock();
        held.meter.used.fetch_sub(held.bytes, Ordering::Relaxed);
        held.bytes = 0;
    });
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
    let credit = meters.decoded.reserve(0).expect("zero bytes");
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
            INGRESS.scope(
                parking_lot::Mutex::new(credit),
                super::admit_inner(st, req, next, queue),
            ),
        )
        .await
}

pub(super) fn queue_bytes(credit: &mut Credit, bytes: usize) -> Result<(), ApiError> {
    credit.grow(bytes).map_err(|_| busy())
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
}
