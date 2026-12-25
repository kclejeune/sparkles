//! Adapt cancellable HTTP transfers to the synchronous RDF parsers and codecs.
use super::{Plan, check_cancelled};
use crate::remote::Remote;
use anyhow::{Context, Result, bail};
use axum::body::Bytes;
use std::io::{self, Read};
use std::time::Duration;

pub(super) struct Transfer<'a> {
    runtime: &'a tokio::runtime::Runtime,
    plan: &'a Plan,
    remote: &'a Remote,
    client: reqwest::Client,
}

impl<'a> Transfer<'a> {
    pub(super) fn new(
        runtime: &'a tokio::runtime::Runtime,
        plan: &'a Plan,
        remote: &'a Remote,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .tls_backend_preconfigured(sparkles_runtime::client_tls()?)
            .connect_timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(concat!("sparkles/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            runtime,
            plan,
            remote,
            client,
        })
    }

    pub(super) fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let request = self.client.request(method, self.remote.url(path));
        match &self.remote.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    // No deadline on a large export. Dropping the pending future interrupts
    // even a server that has stopped sending headers or body bytes entirely.
    fn wait<T>(&self, future: impl Future<Output = reqwest::Result<T>>) -> io::Result<T> {
        check_cancelled(&self.plan.cancelled)?;
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                _ = self.plan.wake.notified() => Err(io::Error::other("export cancelled")),
                result = future => result.map_err(io::Error::other),
            }
        })
    }

    pub(super) fn send(&self, request: reqwest::RequestBuilder) -> Result<Download<'_>> {
        let response = self
            .wait(async { request.send().await })
            .with_context(|| format!("request to {} failed", self.remote.base))?;
        // The response gives the length that is left, so it is read before the first chunk.
        let total = response.content_length().filter(|n| *n > 0);
        Ok(Download {
            transfer: self,
            response,
            chunk: Bytes::new(),
            received: 0,
            total,
            part: None,
        })
    }
}

pub(super) struct Download<'a> {
    transfer: &'a Transfer<'a>,
    response: reqwest::Response,
    chunk: Bytes,
    received: u64,
    /// the length of the body, when the server named it
    total: Option<u64>,
    /// which of how many transfers of the export this is; other bodies are not drawn
    part: Option<(usize, usize)>,
}

/// The progress of transfer `i` of `n` of an export, with `received` bytes of its body.
fn received(received: u64, total: Option<u64>, (i, n): (usize, usize)) -> (f32, String) {
    let (done, message) = match total {
        Some(total) => (
            (received as f64 / total.max(1) as f64).min(1.0),
            sparkles::task::counted_bytes("receiving", received, total),
        ),
        None => (
            0.0,
            format!("receiving · {}", sparkles::error::human_bytes(received)),
        ),
    };
    (((i as f64 + done) / n.max(1) as f64) as f32, message)
}

impl Download<'_> {
    /// Draw this body as transfer `i` of the `n` that make up the export.
    pub(super) fn part(mut self, i: usize, n: usize) -> Self {
        self.part = Some((i, n));
        self
    }

    /// Show the bytes received, against the length of the body when it is known.
    fn report(&self) {
        let bar = &self.transfer.plan.bar;
        let Some(part) = self.part.filter(|_| bar.draws()) else {
            return;
        };
        let (fraction, message) = received(self.received, self.total, part);
        bar.report(fraction, &message);
    }

    /// The bytes received of a drawn body and its length.
    #[cfg(test)]
    pub(super) fn progress(&self) -> Option<(u64, Option<u64>)> {
        self.part.map(|_| (self.received, self.total))
    }

    pub(super) fn status(&self) -> reqwest::StatusCode {
        self.response.status()
    }

    pub(super) fn headers(&self) -> &reqwest::header::HeaderMap {
        self.response.headers()
    }

    pub(super) fn checked(self) -> Result<Self> {
        let status = self.status();
        if status == reqwest::StatusCode::OK {
            return Ok(self);
        }
        if status == reqwest::StatusCode::UNAUTHORIZED {
            bail!(
                "not logged in to {} (run: sparkles auth login --server {})",
                self.transfer.remote.base,
                self.transfer.remote.base
            );
        }
        let mut body = String::new();
        self.take(64 << 10).read_to_string(&mut body)?;
        let msg = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|j| j["error"].as_str().map(str::to_string))
            .unwrap_or_else(|| body.trim().chars().take(300).collect());
        bail!("{status}: {msg}")
    }

    pub(super) fn json(self) -> Result<serde_json::Value> {
        const MAX: u64 = 16 << 20;
        let mut buf = Vec::new();
        self.take(MAX + 1).read_to_end(&mut buf)?;
        anyhow::ensure!(
            buf.len() as u64 <= MAX,
            "prefix response exceeds {MAX} bytes"
        );
        serde_json::from_slice(&buf).context("the server did not answer JSON")
    }
}

impl Read for Download<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.chunk.is_empty() {
            let Some(chunk) = self.transfer.wait(self.response.chunk())? else {
                return Ok(0);
            };
            self.received += chunk.len() as u64;
            self.chunk = chunk;
            self.report();
        }
        let n = self.chunk.len().min(buf.len());
        buf[..n].copy_from_slice(&self.chunk.split_to(n));
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::received;

    #[test]
    fn the_transfers_of_an_export_share_one_range() {
        assert_eq!(
            received(512, Some(1024), (0, 1)),
            (0.5, "receiving · 512 B of 1.0 KiB".into())
        );
        assert_eq!(received(1024, Some(1024), (0, 1)).0, 1.0);
        // four graphs, one after the other
        let mut last = 0.0;
        for i in 0..4 {
            for done in [0, 50, 100] {
                let (fraction, _) = received(done, Some(100), (i, 4));
                assert!(fraction >= last, "{i} {done}: {fraction} < {last}");
                last = fraction;
            }
        }
        assert_eq!(last, 1.0);
        // without a length, only the transfers that are over count as done
        assert_eq!(
            received(300, None, (1, 4)),
            (0.25, "receiving · 300 B".into())
        );
    }
}
