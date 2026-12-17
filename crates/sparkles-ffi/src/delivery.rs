//! Keep SELECT buffer credit alive until the last native copy is delivered or discarded.
use crate::{
    Batch, ErrorKind, Execution, FfiError, FfiQuery, FfiResult, FfiSelectCursor, TimedExecution,
};
use sparkles::sparql::output::OutputReservation;
use std::sync::{Arc, OnceLock};

/// Field order matters: drop the actual payload before returning its credit.
pub struct Delivery<T> {
    pub(crate) payload: T,
    pub(crate) credit: Option<OutputReservation>,
}

impl<T> Delivery<T> {
    pub(crate) fn plain(payload: T) -> Self {
        Self {
            payload,
            credit: None,
        }
    }

    pub(crate) fn map<U>(self, f: impl FnOnce(T) -> U) -> Delivery<U> {
        Delivery {
            payload: f(self.payload),
            credit: self.credit,
        }
    }

    pub(crate) fn cover_copy(&mut self, bytes: usize) -> sparkles::Result<()> {
        if let Some(credit) = &mut self.credit {
            credit.grow_to(credit.bytes().saturating_add(bytes as u64))?;
        }
        Ok(())
    }
}

impl<T> std::ops::Deref for Delivery<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.payload
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for Delivery<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.payload.fmt(f)
    }
}

impl Execution {
    pub(crate) fn variable_bytes(&self) -> usize {
        self.variables.iter().map(|v| v.len() + 4).sum()
    }

    pub(crate) fn wire_bytes(&self) -> usize {
        // kind, variable count, boolean, batch length, done and four f64 timings
        4 + 4 + self.variable_bytes() + 1 + 4 + self.batch.len() + 1 + 32
    }
}

/// UniFFI lowers records after the exported function returns. The JVM owns this
/// single-use guard across lowering, lifting and RustBuffer.free, even if lifting
/// throws. Keeping it separate also covers the last batch and a concurrent close.
#[derive(uniffi::Object, Default)]
pub struct FfiDelivery {
    credit: OnceLock<OutputReservation>,
}

impl FfiDelivery {
    fn handoff<T>(&self, mut delivery: Delivery<T>, wire_bytes: usize) -> FfiResult<T> {
        // UniFFI 0.32 writes into a growing Vec. During doubling the old and
        // replacement allocations can coexist. Admit that peak before lowering.
        delivery.cover_copy(wire_bytes.saturating_mul(3))?;
        if let Some(credit) = delivery.credit {
            self.credit
                .set(credit)
                .map_err(|_| FfiError::new(ErrorKind::Invalid, "delivery already used"))?;
        }
        Ok(delivery.payload)
    }

    fn batch(&self, delivery: Delivery<Batch>) -> FfiResult<Batch> {
        let size = delivery.batch.len() + 5;
        self.handoff(delivery, size)
    }
}

#[uniffi::export]
impl FfiDelivery {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn execute(&self, q: Arc<FfiQuery>, first_rows: u32, auto: bool) -> FfiResult<Execution> {
        let result = q.execute_with(first_rows, auto)?;
        let size = result.wire_bytes();
        self.handoff(result, size).inspect_err(|_| q.release())
    }

    pub fn execute_timed(
        &self,
        q: Arc<FfiQuery>,
        first_rows: u32,
        auto: bool,
    ) -> FfiResult<TimedExecution> {
        let result = q.execute_with_timed(first_rows, auto)?;
        let size = result.execution.wire_bytes() + 8;
        self.handoff(result, size).inspect_err(|_| q.release())
    }

    pub fn query_batch(&self, q: Arc<FfiQuery>, rows: u32) -> FfiResult<Batch> {
        self.batch(q.next_batch(rows)?).inspect_err(|_| q.release())
    }

    pub fn cursor_batch(&self, cursor: Arc<FfiSelectCursor>, rows: u32) -> FfiResult<Batch> {
        self.batch(cursor.next_batch(rows)?)
            .inspect_err(|_| cursor.release())
    }
}
