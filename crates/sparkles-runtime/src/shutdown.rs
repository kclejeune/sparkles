//! Shutdown with a grace period (`serve --shutdown-grace`).
//!
//! On SIGTERM or SIGINT the server reports `draining` on `/api/v1/server/ready`, stops accepting
//! connections and lets the requests in flight finish. Requests still running when the
//! grace period ends are cancelled: shutting the runtime down drops their handler
//! futures, whose guards set the requests' cancellation flags. A cancelled query stops
//! at its next check. A cancelled write stops before its commit and commits nothing; a
//! write already committing finishes its commit. The runtime waits [`CANCEL_WAIT`] for
//! that, and the server then flushes what it keeps in memory and exits.

use std::future::Future;
use std::time::Duration;

/// How long requests cancelled at the end of the grace period have to stop.
pub const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// How the requests in flight at shutdown ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drained {
    /// every request finished (or the server stopped without a signal)
    Finished,
    /// the grace period ended with requests still running; they are cancelled when the
    /// runtime shuts down
    GraceElapsed,
}

/// Run `serve`, a server future that shuts down gracefully once its shutdown signal
/// fires, until it ends. `draining` fires when that signal does; from then on the
/// requests in flight have `grace` to finish.
pub async fn drain<S>(
    serve: S,
    draining: tokio::sync::oneshot::Receiver<()>,
    grace: Duration,
) -> std::io::Result<Drained>
where
    S: Future<Output = std::io::Result<()>>,
{
    tokio::pin!(serve);
    let mut draining = draining;
    tokio::select! {
        r = &mut serve => return r.map(|()| Drained::Finished),
        signalled = &mut draining => {
            if signalled.is_err() {
                // no signal will come: serve as long as the server runs
                return serve.await.map(|()| Drained::Finished);
            }
        }
    }
    tokio::select! {
        r = &mut serve => r.map(|()| Drained::Finished),
        () = tokio::time::sleep(grace) => Ok(Drained::GraceElapsed),
    }
}
