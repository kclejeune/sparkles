//! Accepting connections and ending them (spec F29 §2.1, §10 and §11).

use crate::backend::Backend;
use crate::connection::{self, Admitted, Config, Peer, Phase, Stats};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::time::Instant;

/// The TLS handshakes that run at once.
const MAX_HANDSHAKES: usize = 1024;

/// How long a TLS handshake may take.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait after an `accept` that failed for lack of file descriptors.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// Turns an accepted socket into the stream that carries Bolt, through TLS or not.
pub trait Transport: Send + Sync + 'static {
    type Certificate: Send + Sync + 'static;
    type Stream: AsyncRead + AsyncWrite + Send + Unpin + 'static;

    fn open(
        &self,
        socket: TcpStream,
        peer: SocketAddr,
    ) -> impl Future<Output = io::Result<(Self::Stream, Option<Self::Certificate>)>> + Send;
}

/// Serve connections until `stop` resolves. Then accept no more, close those without an
/// open result or transaction and give the others `grace` to finish.
pub async fn serve<B, T>(
    listener: TcpListener,
    transport: T,
    backend: Arc<B>,
    config: Config,
    stats: Arc<Stats>,
    stop: impl Future<Output = ()> + Send,
) where
    B: Backend,
    T: Transport<Certificate = B::Certificate>,
{
    let (config, transport) = (Arc::new(config), Arc::new(transport));
    let total = Arc::new(Semaphore::new(config.max_connections));
    // the part that connections without a user may take
    let waiting = Arc::new(Semaphore::new((config.max_connections / 4).max(1)));
    let handshakes = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    let (phase, _) = watch::channel(Phase::Open);
    tokio::pin!(stop);
    loop {
        let accepted = tokio::select! {
            biased;
            () = &mut stop => break,
            a = listener.accept() => a,
        };
        let (socket, remote) = match accepted {
            Ok(a) => a,
            Err(e) => {
                tracing::debug!(target: "sparkles::bolt", "accept: {e}");
                tokio::time::sleep(ACCEPT_PAUSE).await;
                continue;
            }
        };
        let accepted = Instant::now();
        // a connection over a limit is closed by dropping its socket
        let Ok(slot) = total.clone().try_acquire_owned() else {
            stats.refused.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let Ok(anonymous) = waiting.clone().try_acquire_owned() else {
            stats.refused.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let Ok(local) = socket.local_addr() else {
            continue;
        };
        let _ = socket.set_nodelay(true);
        let (config, transport) = (config.clone(), transport.clone());
        let (backend, stats) = (backend.clone(), stats.clone());
        let (handshakes, mut phase) = (handshakes.clone(), phase.subscribe());
        tokio::spawn(async move {
            let _slot = slot;
            let opened = async {
                let _turn = handshakes.acquire_owned().await.ok()?;
                tokio::time::timeout(HANDSHAKE_TIMEOUT, transport.open(socket, remote))
                    .await
                    .ok()?
                    .inspect_err(|e| {
                        tracing::debug!(target: "sparkles::bolt", %remote, "TLS handshake: {e}");
                    })
                    .ok()
            };
            let opened = tokio::select! {
                o = opened => o,
                _ = phase.wait_for(|p| *p != Phase::Open) => return,
            };
            let Some((stream, certificate)) = opened else {
                stats.handshakes_failed.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let peer = Peer {
                remote,
                local,
                certificate,
            };
            let admitted = Admitted {
                accepted,
                anonymous,
                phase,
            };
            connection::serve(stream, peer, backend, config, stats, admitted).await;
        });
    }
    drop(listener);
    phase.send_replace(Phase::Draining);
    let _ = tokio::time::timeout(config.shutdown_grace, phase.closed()).await;
    phase.send_replace(Phase::Stopped);
    // the queries stop at their next look at the cancellation
    let _ = tokio::time::timeout(Duration::from_secs(5), phase.closed()).await;
}
