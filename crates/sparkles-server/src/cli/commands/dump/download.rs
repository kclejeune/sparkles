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
        Ok(Download {
            transfer: self,
            response,
            chunk: Bytes::new(),
            received: 0,
        })
    }
}

pub(super) struct Download<'a> {
    transfer: &'a Transfer<'a>,
    response: reqwest::Response,
    chunk: Bytes,
    received: u64,
}

impl Download<'_> {
    /// Show the bytes received, against the length of the body when the server named it.
    fn report(&self) {
        let bar = &self.transfer.plan.bar;
        if !bar.draws() {
            return;
        }
        match self.response.content_length().filter(|n| *n > 0) {
            Some(total) => bar.report(
                self.received as f32 / total as f32,
                &sparkles::task::counted_bytes("receiving", self.received, total),
            ),
            None => bar.report(
                0.0,
                &format!(
                    "receiving · {}",
                    sparkles::error::human_bytes(self.received)
                ),
            ),
        }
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
