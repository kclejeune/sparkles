//! The request's account as the compiler and the result shaper charge it.
//!
//! One [`OutputBudget`] holds the memory limit, the row limit, the deadline and the
//! cancellation of a request. Every query of the request charges it, and what this crate
//! builds between the queries is admitted here before it is allocated.

use crate::error::Result;
use sparkles_core::sparql::output::{OutputBudget, OutputReservation};

/// How many small steps pass between two looks at the deadline and the cancellation.
const STRIDE: u32 = 1024;

/// The unit in which a reservation grows, so that small values share one admission.
const UNIT: u64 = 1024;

/// Memory that one stage holds. It returns when the meter drops, so a structure that the
/// meter pays for is declared before it.
pub(crate) struct Meter {
    held: OutputReservation,
    used: u64,
    steps: u32,
    budget: OutputBudget,
}

impl Meter {
    pub fn new(budget: &OutputBudget) -> Result<Meter> {
        Ok(Meter {
            held: budget.reserve(0)?,
            used: 0,
            steps: 0,
            budget: budget.clone(),
        })
    }

    pub fn budget(&self) -> &OutputBudget {
        &self.budget
    }

    /// Admit `bytes` more.
    pub fn add(&mut self, bytes: u64) -> Result<()> {
        let used = self.used.saturating_add(bytes);
        if used > self.held.bytes() {
            self.held
                .grow_to(used.checked_next_multiple_of(UNIT).unwrap_or(used))?;
        }
        self.used = used;
        self.tick()
    }

    /// Forget what was used. The memory admitted stays for the next use.
    pub fn reset(&mut self) {
        self.used = 0;
    }

    /// Admit `count` values of `each` bytes.
    pub fn many(&mut self, count: usize, each: usize) -> Result<()> {
        self.add((count as u64).saturating_mul(each as u64))
    }

    /// One step of a loop: now and then, stop at the deadline or a cancellation.
    pub fn tick(&mut self) -> Result<()> {
        self.steps += 1;
        if self.steps >= STRIDE {
            self.steps = 0;
            self.budget.check()?;
        }
        Ok(())
    }

    /// Refuse a table of more rows than the request allows.
    pub fn rows(&self, count: usize) -> Result<()> {
        Ok(self.budget.check_rows(count)?)
    }
}

/// An account without limits, for unit tests.
#[cfg(test)]
pub(crate) fn unlimited() -> Meter {
    let store = sparkles_core::store::Store::in_memory(Default::default());
    let budget = OutputBudget::for_request(store.snapshot(), &Default::default()).unwrap();
    Meter::new(&budget).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CypherError;
    use sparkles_core::Error;
    use sparkles_core::sparql::QueryOptions;
    use sparkles_core::store::Store;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn meter(opts: &QueryOptions) -> Meter {
        let store = Store::in_memory(Default::default());
        Meter::new(&OutputBudget::for_request(store.snapshot(), opts).unwrap()).unwrap()
    }

    #[test]
    fn parsing_and_expansion_stop_at_a_cancellation() {
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = QueryOptions {
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let mut m = meter(&opts);
        let list = serde_json::json!(vec![1; 5000]);
        let text = format!("RETURN {list}");
        crate::parser::parse(&text, &mut m).unwrap();
        crate::value::Const::from_json(&list, &mut m).unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert!(matches!(
            crate::parser::parse(&text, &mut m),
            Err(CypherError::Engine(Error::Cancelled))
        ));
        assert!(matches!(
            crate::value::Const::from_json(&list, &mut m),
            Err(CypherError::Engine(Error::Cancelled))
        ));
    }

    #[test]
    fn stages_share_one_limit() {
        let opts = QueryOptions {
            max_memory_bytes: Some(1 << 20),
            max_rows: Some(10),
            ..Default::default()
        };
        let mut a = meter(&opts);
        let mut b = Meter::new(a.budget()).unwrap();
        a.add(700_000).unwrap();
        assert!(matches!(
            b.add(700_000),
            Err(CypherError::Engine(Error::BudgetExceeded(_)))
        ));
        assert!(a.rows(10).is_ok() && a.rows(11).is_err());
    }
}
