//! Pull-driven SERVICE transport. The future stays pinned across control checks.
//! Dropping it cancels a stalled send or body read without a detached HTTP worker.
use super::{Failure, OutboundPolicy, RequestBudget, request_failure, timed_out, too_large};
use crate::{Error, Result};
use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) struct Response {
    pub(crate) status: reqwest::StatusCode,
    pub(crate) content_type: String,
    pub(crate) body: Body,
}

struct Transfer {
    budget: Arc<RequestBudget>,
    start: Instant,
    allowance: Duration,
    cancelled: Box<dyn Fn() -> bool + Send>,
    runtime: Option<tokio::runtime::Runtime>,
    observation: Option<(Arc<crate::sparql::svccache::ServiceCache>, String)>,
}

impl Drop for Transfer {
    fn drop(&mut self) {
        // A consumer can leave its cursor idle beyond the fixed transfer deadline.
        self.budget
            .spend_time(self.start.elapsed().min(self.allowance));
        self.budget.root().time.lock().active -= 1;
        if let Some((cache, host)) = &self.observation {
            cache.observe(host, self.start.elapsed().min(self.allowance).as_secs_f64());
        }
        if let Some(runtime) = self.runtime.take() {
            // A system resolver call can outlive its cancelled DNS future.
            runtime.shutdown_background();
        }
    }
}

impl Transfer {
    fn check(&self) -> Result<Duration> {
        if (self.cancelled)() {
            return Err(Error::Cancelled);
        }
        self.allowance
            .checked_sub(self.start.elapsed())
            .ok_or_else(|| Error::Service(timed_out(self.allowance)))
    }

    fn wait<T>(&self, future: impl Future<Output = reqwest::Result<T>>, url: &str) -> Result<T> {
        self.runtime
            .as_ref()
            .expect("active transfer")
            .block_on(async {
                let mut pending = std::pin::pin!(future);
                loop {
                    let left = self.check()?;
                    if let Ok(result) =
                        tokio::time::timeout(left.min(Duration::from_millis(20)), &mut pending)
                            .await
                    {
                        self.check()?;
                        return result.map_err(|e| {
                            Error::Service(if e.is_timeout() {
                                timed_out(self.allowance)
                            } else {
                                request_failure(url, &e)
                            })
                        });
                    }
                }
            })
    }
}

pub(crate) struct Body {
    response: reqwest::Response,
    transfer: Transfer,
    chunk: Option<Box<dyn AsRef<[u8]> + Send>>,
    offset: usize,
    remaining: u64,
    limit: u64,
}

impl Read for Body {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        self.transfer.check().map_err(io::Error::other)?;
        loop {
            if let Some(chunk) = &self.chunk {
                let bytes = &chunk.as_ref().as_ref()[self.offset..];
                let n = bytes.len().min(output.len());
                output[..n].copy_from_slice(&bytes[..n]);
                self.offset += n;
                if n == bytes.len() {
                    self.chunk = None;
                }
                if n != 0 {
                    return Ok(n);
                }
            }
            let url = self.response.url().clone();
            let Some(chunk) = self
                .transfer
                .wait(self.response.chunk(), url.as_str())
                .map_err(io::Error::other)?
            else {
                return Ok(0);
            };
            let n = chunk.len() as u64;
            self.transfer
                .budget
                .spend_bytes(n)
                .map_err(|b| io::Error::other(Error::BudgetExceeded(b)))?;
            self.remaining = self
                .remaining
                .checked_sub(n)
                .ok_or_else(|| io::Error::other(too_large(self.limit)))?;
            self.chunk = Some(Box::new(chunk));
            self.offset = 0;
        }
    }
}

pub(crate) fn open(
    policy: &OutboundPolicy,
    parent: &Arc<RequestBudget>,
    url: &str,
    query: &str,
    timeout: Duration,
    cache: &Arc<crate::sparql::svccache::ServiceCache>,
    cancelled: impl Fn() -> bool + Send + 'static,
) -> Result<Response> {
    let failure = |f: Failure| {
        f.into_error(&format!("SERVICE <{url}>"), |m| {
            Error::Service(format!("<{url}>: {m}"))
        })
    };
    #[cfg(any(test, feature = "failpoints"))]
    if super::probe::intercept(url) {
        return Err(Error::Service("owned test refused outbound send".into()));
    }
    let target = policy.check_url(url).map_err(failure)?;
    // A parallel wave already reserved the parent share. A nested reservation
    // draws only from that share, and direct requests reserve atomically too.
    let start = Instant::now();
    let budget = parent
        .share(timeout.min(policy.timeout))
        .ok_or(Error::Timeout)?;
    let allowance = budget.remaining_time();
    {
        let mut ledger = budget.root().time.lock();
        if ledger.service_slots(policy.service_parallel_max) == 0 {
            // Admission has no wait time. An outer cursor can own the last
            // slot until this very pull returns. SILENT must see the refusal.
            return Err(Error::Timeout);
        }
        ledger.active += 1;
    }
    let mut transfer = Transfer {
        budget,
        start,
        allowance,
        cancelled: Box::new(cancelled),
        runtime: None,
        observation: None,
    };
    transfer.runtime = Some(
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
    );
    let failed = Arc::default();
    let client = policy
        .async_client(false, url, start + allowance, &failed, &Default::default())
        .map_err(|e| Error::Service(e.to_string()))?;
    let host = target.host_str().unwrap_or_default().to_owned();
    let mut request = client
        .post(target)
        .header(
            "Accept",
            "application/sparql-results+json, application/sparql-results+xml;q=0.8",
        )
        .form(&[("query", query)]);
    if let Some(hook) = super::HOOK.get() {
        let mut headers = Vec::new();
        hook(&mut |k, v| headers.push((k.to_string(), v.to_string())));
        for (key, value) in headers {
            request = request.header(key, value);
        }
    }
    #[cfg(any(test, feature = "failpoints"))]
    super::probe::pause_before_send(url);
    let request = request.timeout(transfer.check()?);
    transfer.observation = Some((cache.clone(), host));
    let response = transfer
        .wait(async move { request.send().await }, url)
        .map_err(|e| match e {
            Error::Service(message) => {
                failure(failed.lock().take().unwrap_or(Failure::Failed(message)))
            }
            local => local,
        })?;
    let limit = policy.max_response_bytes;
    if let Some(n) = response.content_length() {
        if n > limit {
            return Err(Error::Service(too_large(limit)));
        }
        if n > transfer.budget.remaining_bytes() {
            return Err(Error::BudgetExceeded(
                transfer
                    .budget
                    .exceeded(transfer.budget.bytes().saturating_add(n)),
            ));
        }
    }
    Ok(Response {
        status: response.status(),
        content_type: response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned(),
        body: Body {
            response,
            transfer,
            chunk: None,
            offset: 0,
            remaining: limit,
            limit,
        },
    })
}
