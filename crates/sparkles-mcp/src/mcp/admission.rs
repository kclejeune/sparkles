//! Bound requests waiting for execution independently of running tool calls.
//! A long-lived subscription must never consume the last ordinary or control slot.

use super::notify::MAX_SUBSCRIPTIONS;
use super::retained::ResponseSlot;
use rmcp::model::{ErrorCode, ErrorData};
use std::sync::Arc;
use tokio::sync::Semaphore;

pub(super) const MIN_REQUEST_SLOTS: usize = 64;

pub(super) struct RequestLimits {
    ordinary: Arc<Semaphore>,
    watches: Arc<Semaphore>,
    cancel: Arc<Semaphore>,
}

impl RequestLimits {
    pub(super) fn new(max_concurrent: usize) -> Self {
        Self {
            ordinary: Arc::new(Semaphore::new(max_concurrent.max(MIN_REQUEST_SLOTS))),
            watches: Arc::new(Semaphore::new(MAX_SUBSCRIPTIONS)),
            cancel: Arc::new(Semaphore::new(1)),
        }
    }

    pub(super) fn admit(&self, method: &str) -> Option<ResponseSlot> {
        let slots = match method {
            "subscriptions/listen" => &self.watches,
            "tasks/cancel" => &self.cancel,
            _ => &self.ordinary,
        };
        let permit = slots.clone().try_acquire_owned().ok()?;
        let mut slot = ResponseSlot::open();
        slot.admission = Some(Arc::new(permit));
        Some(slot)
    }
}

pub(super) fn overloaded() -> ErrorData {
    ErrorData::new(
        ErrorCode(-32000),
        "No free MCP request slots",
        Some(serde_json::json!({"commitState": "not_started"})),
    )
}

#[test]
fn session_copies_hold_capacity_without_starving_control_traffic() {
    let limits = RequestLimits::new(1);
    let mut requests: Vec<_> = (0..MIN_REQUEST_SLOTS)
        .map(|_| limits.admit("tools/call").unwrap())
        .collect();
    let pending = requests.last().unwrap().clone();
    requests.pop();
    assert!(limits.admit("ping").is_none());
    let cancel = limits.admit("tasks/cancel").unwrap();
    assert!(limits.admit("tasks/cancel").is_none());
    assert!(limits.admit("subscriptions/listen").is_some());
    drop(cancel);
    assert!(limits.admit("tasks/cancel").is_some());
    drop(pending);
    assert!(limits.admit("ping").is_some());
}
