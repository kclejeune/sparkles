//! Single-pass encoding for responses that need a complete document before headers.
use axum::body::Bytes;
use sparkles::{Budget, BudgetKind, Error};
use sparkles_runtime::linked_data::MemoryCharge;
use std::io::{self, Write};

/// A body under the memory and result-size budgets of its request.
pub struct Buffer {
    data: Vec<u8>,
    memory: MemoryCharge,
    limit: Option<u64>,
    failure: Option<Error>,
}

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Buffer {
    fn append(&mut self, bytes: &[u8]) -> sparkles::Result<()> {
        let end = self.data.len().saturating_add(bytes.len());
        if let Some(limit) = self.limit
            && end as u64 > limit
        {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::ResultBytes,
                limit,
                requested: end as u64,
            }));
        }
        let old = self.data.capacity();
        if end > old {
            // Avoid refusing a document that fits exactly because Vec rounds up.
            let remaining = self.memory.engine_budget()?.unwrap_or(u64::MAX);
            let target = end
                .max(old.saturating_mul(2))
                .min(self.limit.unwrap_or(u64::MAX) as usize)
                .min(old.saturating_add(remaining as usize))
                .max(end);
            if self.memory.charge((target - old) as u64).is_err() {
                self.memory.charge((end - old) as u64)?;
                self.data.reserve_exact(end - self.data.len());
            } else {
                self.data.reserve_exact(target - self.data.len());
            }
        }
        self.data.extend_from_slice(bytes);
        Ok(())
    }
}

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.append(bytes).map_err(|error| {
            self.failure = Some(error);
            io::Error::other("response budget exhausted")
        })?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn json(
    value: &impl serde::Serialize,
    memory: MemoryCharge,
    limit: Option<u64>,
) -> sparkles::Result<Bytes> {
    write(memory, limit, |buf| {
        serde_json::to_writer(buf, value).map_err(|e| Error::Invalid(e.to_string()))
    })
}

/// The body that `f` writes. A budget that stopped it is the error, whatever `f` makes of
/// the failed write.
pub fn write<E: From<Error>>(
    memory: MemoryCharge,
    limit: Option<u64>,
    f: impl FnOnce(&mut Buffer) -> Result<(), E>,
) -> Result<Bytes, E> {
    let mut buf = Buffer {
        data: Vec::new(),
        memory,
        limit,
        failure: None,
    };
    if let Err(e) = f(&mut buf) {
        return Err(buf.failure.take().map_or(e, E::from));
    }
    // Formatter scratch storage dies with the blocking call. A slow receiver
    // only needs to retain the encoded buffer's capacity.
    buf.memory.retain(buf.data.capacity() as u64);
    Ok(Bytes::from_owner(buf))
}

#[cfg(feature = "fmt")]
pub fn text(text: String, mut memory: MemoryCharge) -> sparkles::Result<Bytes> {
    memory.charge(text.capacity() as u64)?;
    memory.retain(text.capacity() as u64);
    Ok(Bytes::from_owner(Buffer {
        data: text.into_bytes(),
        memory,
        limit: None,
        failure: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles::sparql::pool::QueryPool;
    #[cfg(feature = "fmt")]
    #[test]
    fn slow_text_receiver_retains_only_the_formatted_buffer() {
        let pool = QueryPool::new(16 << 20);
        let grant = std::sync::Arc::new(pool.try_grant(16 << 20).unwrap());
        let mut memory = MemoryCharge::new(Some(grant), None);
        memory.charge(1 << 20).unwrap();
        let body = String::from("SELECT * WHERE {}");
        let size = body.capacity() as u64;
        let bytes = text(body, memory).unwrap();
        assert_eq!(pool.granted(), size);
        drop(bytes);
        assert_eq!(pool.granted(), 0);
    }

    #[test]
    fn exact_wire_limit_includes_escaping_and_slices_retain_credit() {
        let value = serde_json::json!({"nested":[["é\n\"".repeat(100_000)]]});
        let expected = serde_json::to_vec(&value).unwrap();
        let size = expected.len() as u64;
        let pool = QueryPool::new(16 << 20);
        let grant = std::sync::Arc::new(pool.try_grant(16 << 20).unwrap());
        assert_eq!(pool.granted(), 16 << 20);
        let memory = || MemoryCharge::new(Some(grant.clone()), Some(size));
        let mut with_workspace = MemoryCharge::new(Some(grant.clone()), Some(size + 1024));
        with_workspace.charge(1024).unwrap();
        let bytes = json(&value, with_workspace, Some(size)).unwrap();
        assert_eq!(bytes.as_ref(), expected);
        let last = bytes.slice(expected.len() - 1..);
        drop(bytes);
        assert_eq!(grant.used(), size);
        assert_eq!(pool.granted(), size);
        drop(last);
        assert_eq!(grant.used(), 0);
        assert!(
            matches!(json(&value,memory(),Some(size-1)),Err(Error::BudgetExceeded(b)) if b.kind==BudgetKind::ResultBytes && b.requested==size)
        );
        assert_eq!(grant.used(), 0);
    }
}
