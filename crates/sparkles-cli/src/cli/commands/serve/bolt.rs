//! The Bolt listener's flags, its start and its end (spec F29 §2.1).

use crate::state::AppState;
use anyhow::{Context, Result, ensure};
use sparkles_http::bolt::{Config, Transport, serve};
use sparkles_runtime::exposure;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// The most bytes of a message when `--max-query-body-mb 0` lifts the limit of HTTP.
const MAX_MESSAGE: usize = 1 << 30;
/// How much longer than its own grace the listener may take to end.
const LATE: Duration = Duration::from_secs(2);

#[derive(clap::Args, Clone, Debug)]
#[group(skip)]
pub struct BoltArgs {
    /// Answer read-only Cypher from Neo4j drivers over the Bolt protocol on this address,
    /// such as 127.0.0.1:7687. A non-loopback address needs --auth-config or
    /// --allow-open-network. With --tls-cert the listener accepts only TLS
    #[arg(long, value_name = "HOST:PORT")]
    pub bolt_bind: Option<String>,
    /// The dataset, or DATASET@BRANCH, for Bolt clients that name no database or name
    /// `neo4j`
    #[arg(long, value_name = "NAME", requires = "bolt_bind")]
    pub bolt_default_dataset: Option<String>,
    /// The address that Bolt routing tables give to clients, for a server behind a port
    /// mapping or a load balancer
    #[arg(long, value_name = "HOST:PORT", requires = "bolt_bind")]
    pub bolt_advertised_address: Option<String>,
    /// The most open Bolt connections. A quarter of them may be without a login
    #[arg(
        long,
        value_name = "N",
        default_value_t = 1024,
        value_parser = clap::value_parser!(u32).range(1..=1_000_000),
        requires = "bolt_bind"
    )]
    pub bolt_max_connections: u32,
    /// Close a Bolt connection without an open result or transaction after this many
    /// seconds without a message
    #[arg(
        long,
        value_name = "SECS",
        default_value_t = 3600,
        value_parser = clap::value_parser!(u32).range(1..),
        requires = "bolt_bind"
    )]
    pub bolt_idle_timeout: u32,
    /// End a Bolt transaction or a paused result after this many seconds without a
    /// message
    #[arg(
        long,
        value_name = "SECS",
        default_value_t = 60,
        value_parser = clap::value_parser!(u32).range(1..),
        requires = "bolt_bind"
    )]
    pub bolt_transaction_idle_timeout: u32,
}

/// The listener as a task.
pub struct Running {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl BoltArgs {
    /// Refuse a listener that the exposure rules forbid, and values that no client can
    /// use.
    pub fn check(&self, auth: bool, allow_open: bool) -> Result<()> {
        let Some(addr) = &self.bolt_bind else {
            return Ok(());
        };
        exposure::check_bolt_bind(addr, auth, allow_open)?;
        if let Some(a) = &self.bolt_advertised_address {
            ensure!(
                sparkles_http::bolt::valid_address(a),
                "--bolt-advertised-address '{a}': expected HOST:PORT, such as db.example.org:7687"
            );
        }
        ensure!(
            self.bolt_default_dataset.as_deref() != Some(""),
            "--bolt-default-dataset expects a dataset name"
        );
        Ok(())
    }

    pub fn warning(&self, tls: bool) -> Option<String> {
        exposure::bolt_warning(self.bolt_bind.as_deref()?, tls)
    }

    /// Bind the address and serve it, or do nothing without `--bolt-bind`.
    pub async fn start(
        &self,
        st: &Arc<AppState>,
        #[cfg(feature = "tls")] tls: Option<&super::listener::Listener>,
        #[cfg(not(feature = "tls"))] _: Option<&std::convert::Infallible>,
        grace: Duration,
    ) -> Result<Option<Running>> {
        let Some(addr) = &self.bolt_bind else {
            return Ok(None);
        };
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .with_context(|| format!("binding --bolt-bind {addr}"))?;
        let bound = listener
            .local_addr()
            .context("reading the Bolt listener address")?;
        #[cfg(feature = "tls")]
        let transport = match tls {
            Some((certs, client_auth)) => {
                let tls = crate::tls::ServerTls::new(certs.clone(), client_auth.clone())?;
                Transport::Tls(crate::tls::Sessions::new(tls))
            }
            None => Transport::Plain,
        };
        #[cfg(not(feature = "tls"))]
        let transport = Transport::Plain;
        let scheme = match transport {
            Transport::Plain => "bolt",
            #[cfg(feature = "tls")]
            Transport::Tls(_) => "bolt+s",
        };
        tracing::info!(target: "sparkles", "Bolt at {scheme}://{bound}");
        let default = st.default_timeout;
        let config = Config {
            max_connections: self.bolt_max_connections as usize,
            idle_timeout: Duration::from_secs(self.bolt_idle_timeout.into()),
            transaction_idle_timeout: Duration::from_secs(
                self.bolt_transaction_idle_timeout.into(),
            ),
            timeout: Some(default),
            // as over HTTP, a client may always ask for the default
            max_timeout: st.limits.max_timeout.map(|m| m.max(default)),
            write_timeout: Some(st.stream_idle_timeout),
            max_message: st
                .limits
                .max_query_body_bytes
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(MAX_MESSAGE),
            shutdown_grace: grace,
            advertised_address: self.bolt_advertised_address.clone(),
            version: env!("CARGO_PKG_VERSION").into(),
        };
        let (stop, stopped) = oneshot::channel();
        let default = self.bolt_default_dataset.clone();
        let task = tokio::spawn(serve(
            st.clone(),
            listener,
            transport,
            default,
            config,
            async {
                let _ = stopped.await;
            },
        ));
        Ok(Some(Running {
            stop: Some(stop),
            task,
        }))
    }
}

impl Running {
    /// What makes the listener stop.
    pub fn stopper(&mut self) -> Option<oneshot::Sender<()>> {
        self.stop.take()
    }

    /// Wait for the listener's end after it was told to stop.
    pub async fn stopped(self, grace: Duration) {
        if tokio::time::timeout(grace.saturating_add(LATE), self.task)
            .await
            .is_err()
        {
            tracing::warn!(target: "sparkles", "the Bolt listener did not end in time");
        }
    }
}
