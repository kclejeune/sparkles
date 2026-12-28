use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// A task that runs until cancelled or until `stop` is set; it reports `queued`
/// first when `queued`.
pub(crate) fn spin(
    st: &Arc<AppState>,
    dataset: &str,
    cancellable: bool,
    stop: Arc<AtomicBool>,
) -> String {
    let id = st.next_task_id();
    st.start_task_opts(id.clone(), "test", dataset, None, cancellable, move |h| {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(30) && !stop.load(Ordering::Relaxed) {
            if h.is_cancelled() {
                return Err(sparkles::Error::Cancelled.into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok("stopped".into())
    });
    id
}

pub(crate) async fn wait_done(st: &AppState, id: &str) -> sparkles_runtime::state::Task {
    wait_task_done(st, id, Duration::from_secs(30), Duration::from_millis(5)).await
}
