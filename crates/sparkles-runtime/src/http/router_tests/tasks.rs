//! Task helpers shared by `sparkles-runtime` router tests.

use crate::state::AppState;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[allow(dead_code)]
pub(super) fn spin(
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

pub(super) async fn wait_done(st: &AppState, id: &str) -> crate::state::Task {
    let t0 = Instant::now();
    loop {
        let t = st
            .tasks
            .lock()
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .unwrap();
        if !t.active() {
            return t;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "task {id} did not end"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
