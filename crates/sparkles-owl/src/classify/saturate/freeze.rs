//! The last busy worker owns a stable snapshot until all proof jobs have joined.
//! Helpers run in the classifier pool, without taking work or permits from the
//! saturation queue. Each phase has at most the configured number of participants.

use super::super::helpers;
use super::*;

// Avoid waking helpers for small snapshots.
const ROWS_PER_JOB: usize = 4096;

impl Run<'_> {
    fn proof_parts<T: Send>(
        &self,
        mut parts: impl Iterator<Item = T>,
        f: impl Fn(T) -> Result<(), ()> + Sync,
    ) -> Option<()> {
        let Some(first) = parts.next() else {
            return Some(());
        };
        let run = |part| {
            let _halt = HaltOnPanic::new(self);
            if f(part).is_err() && !self.stopped() {
                // A poll publishes its own stop. Only size overflow has none.
                self.peak.fetch_max(usize::MAX, Ordering::Relaxed);
                self.halt(STOP_MEMORY);
            }
        };
        if let Some(second) = parts.next() {
            let job = &run;
            helpers::scope(|scope| {
                for part in std::iter::once(second).chain(parts) {
                    scope.spawn(move || job(part));
                }
                job(first);
            });
        } else {
            run(first);
        }
        self.proof_poll().then_some(())
    }

    fn proof_tick(&self) -> impl FnMut(usize) -> Result<(), ()> + '_ {
        let mut steps = 0usize;
        move |_| {
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(32) && !self.proof_poll() {
                Err(())
            } else {
                Ok(())
            }
        }
    }

    // No worker can change the balance during freeze. Check the full live
    // estimate before posting a debit, including queued and inherited bytes.
    fn proof_debit(&self, bytes: Option<usize>) -> Option<ReservationDebit<'_, '_>> {
        let held = self.memory.load(Ordering::Relaxed);
        let queued = self.queued.load(Ordering::Relaxed);
        let used = bytes
            .and_then(|b| held.checked_add(b))
            .and_then(|b| self.estimate_memory(b, queued));
        if used.is_none_or(|u| self.bounds.max_memory.is_some_and(|m| u > m)) {
            self.peak
                .fetch_max(used.unwrap_or(usize::MAX), Ordering::Relaxed);
            self.halt(STOP_MEMORY);
            return None;
        }
        let bytes = bytes?;
        // check_debit posts the debit before calling the pool or polling.
        let debit = ReservationDebit { run: self, bytes };
        self.check_debit(0, bytes, 0).1.then_some(debit)
    }

    pub(super) fn freeze_proofs_inner(&self, optional: bool) -> Option<SuccessorProofs> {
        if !self.proof_poll() {
            return None;
        }
        let n = self.ctx.len();
        let workers = self.bounds.threads.max(1).min((n / ROWS_PER_JOB).max(1));
        let chunk = n.div_ceil(workers).max(1);
        let available = self.bounds.max_memory.map_or(usize::MAX, |cap| {
            let held = self.memory.load(Ordering::Relaxed);
            let queued = self.queued.load(Ordering::Relaxed);
            cap.saturating_sub(self.estimate_memory(held, queued).unwrap_or(usize::MAX))
        });
        // Count without allocating anything. In particular a declined optional
        // freeze must not consume any of a shared pool's high-water grant.
        let total = AtomicUsize::new(0);
        self.proof_parts(self.ctx.chunks(chunk).enumerate(), |(j, rows)| {
            let mut tick = self.proof_tick();
            let mut len = 0usize;
            for (i, slot) in rows.iter().enumerate() {
                tick(1)?;
                if !matches!(self.ix.head((j * chunk + i) as Ex).node, Node::Nominal(_))
                    && let Some(c) = slot.get()
                {
                    len = len.checked_add(c.st.lock().subs.len()).ok_or(())?;
                }
            }
            total
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(len))
                .map_err(|_| ())?;
            Ok(())
        })?;
        let len = total.into_inner();
        let slots = n + 1;
        let base = slots
            .checked_mul(size_of::<usize>())
            .and_then(|b| b.checked_add(len.checked_mul(size_of::<Ex>())?));
        if optional && available <= base.unwrap_or(usize::MAX).saturating_mul(4) {
            return Some(SuccessorProofs::default());
        }
        let spare = available.saturating_sub(base.unwrap_or(usize::MAX));
        let scratch = n.saturating_mul(size_of::<Ex>() + size_of::<usize>());
        let mut expand = n > 0
            && self
                .ix
                .horn
                .as_ref()
                .is_some_and(|h| h.has_fresh_subsumptions() && h.defer.is_none())
            && spare > scratch.saturating_mul(4);
        // The expansion decision and row cap use the original single traversal
        // budget at every width. Only spend additional headroom on concurrency.
        let workers = if !expand {
            workers
        } else if self.bounds.charge.is_some() {
            1
        } else {
            workers.min(spare / 4 / scratch)
        };
        let chunk = n.div_ceil(workers).max(1);
        let _scratch = if expand {
            Some(self.proof_debit(scratch.checked_mul(workers))?)
        } else {
            None
        };
        let mut table = self.proof_debit(base)?;
        let mut at = vec![0usize; slots];
        let mut extra = 0;
        if expand {
            let cap = ((spare - scratch) / 8 / size_of::<Ex>()).min(16_000_000);
            let count = AtomicUsize::new(0);
            self.proof_parts(at[1..].chunks_mut(chunk).enumerate(), |(j, rows)| {
                let mut tick = self.proof_tick();
                let mut walk = ProofWalk::new(n, &mut tick)?;
                let mut local = 0usize;
                for (i, row) in rows.iter_mut().enumerate() {
                    tick(1)?;
                    let root = j * chunk + i;
                    if self.ctx[root].get().is_none()
                        && matches!(self.ix.head(root as Ex).node, Node::Fresh(_))
                    {
                        walk.visit(self, root as Ex, &mut tick, &mut |_| *row += 1)?;
                        local = local.saturating_add(*row);
                        if local > cap || count.load(Ordering::Relaxed) > cap {
                            break;
                        }
                    }
                }
                let _ = count.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_add(local))
                });
                Ok(())
            })?;
            extra = count.into_inner();
            if extra > cap {
                expand = false;
                extra = 0;
            }
        }
        let mut extra_debit = if extra > 0 {
            Some(self.proof_debit(extra.checked_mul(size_of::<Ex>()))?)
        } else {
            None
        };
        // Store inclusive local ends in the final offset array. Only one
        // total per range needs to be read by the coordinator.
        self.proof_parts(at[1..].chunks_mut(chunk).enumerate(), |(j, rows)| {
            let mut tick = self.proof_tick();
            let mut end = 0usize;
            for (i, row) in rows.iter_mut().enumerate() {
                tick(1)?;
                let root = j * chunk + i;
                let size = if !matches!(self.ix.head(root as Ex).node, Node::Nominal(_))
                    && let Some(c) = self.ctx[root].get()
                {
                    c.st.lock().subs.len()
                } else if expand {
                    *row
                } else {
                    0
                };
                end = end.checked_add(size).ok_or(())?;
                *row = end;
            }
            Ok(())
        })?;
        let mut labels = vec![0; len + extra];
        let mut rest = &mut labels[..];
        let mut offset = 0usize;
        let ranges = at[1..].chunks_mut(chunk).enumerate().map(|(j, rows)| {
            let size = rows[rows.len() - 1];
            let (slice, tail) = std::mem::take(&mut rest).split_at_mut(size);
            rest = tail;
            let start = offset;
            offset += size;
            (j * chunk, start, rows, slice)
        });
        self.proof_parts(ranges, |(first, start, rows, slice)| {
            let mut tick = self.proof_tick();
            let mut walk = ProofWalk::new(if expand { n } else { 0 }, &mut tick)?;
            let mut prev = 0;
            for (i, end) in rows.iter_mut().enumerate() {
                tick(1)?;
                let row = &mut slice[prev..*end];
                prev = *end;
                *end += start;
                if row.is_empty() {
                    continue;
                }
                let root = first + i;
                let mut dst = row.iter_mut();
                if let Some(c) = self.ctx[root].get() {
                    for &e in &c.st.lock().subs {
                        tick(1)?;
                        *dst.next().unwrap() = e;
                    }
                } else {
                    walk.visit(self, root as Ex, &mut tick, &mut |e| {
                        *dst.next().unwrap() = e
                    })?;
                }
                debug_assert!(dst.next().is_none());
                sort_expression_ids(row, &mut tick)?;
            }
            Ok(())
        })?;
        debug_assert_eq!(offset, labels.len());
        table.bytes = 0;
        if let Some(d) = &mut extra_debit {
            d.bytes = 0;
        }
        Some(SuccessorProofs { at, labels })
    }
}

struct ProofWalk {
    seen: Vec<usize>,
    stack: Vec<Ex>,
}

impl ProofWalk {
    fn new(n: usize, tick: &mut impl FnMut(usize) -> Result<(), ()>) -> Result<Self, ()> {
        let mut seen = Vec::with_capacity(n);
        for _ in 0..n {
            tick(1)?;
            seen.push(0);
        }
        Ok(Self {
            seen,
            stack: Vec::with_capacity(n),
        })
    }
    // A worker visits each root at most once per pass. Use its id as
    // the stamp, including for cycles through unstarted conjunctions.
    fn visit(
        &mut self,
        run: &Run<'_>,
        root: Ex,
        tick: &mut impl FnMut(usize) -> Result<(), ()>,
        emit: &mut impl FnMut(Ex),
    ) -> Result<(), ()> {
        let Self { seen, stack } = self;
        let n = seen.len();
        let stamp = root as usize + 1;
        seen[root as usize] = stamp;
        stack.push(root);
        while let Some(x) = stack.pop() {
            tick(1)?;
            if let Some(c) = run.ctx[x as usize].get() {
                for &e in &c.st.lock().subs {
                    tick(1)?;
                    if (e as usize) < n
                        && seen[e as usize] != stamp
                        && matches!(run.ix.head(e).node, Node::Fresh(_) | Node::Class(_))
                    {
                        seen[e as usize] = stamp;
                        emit(e);
                    }
                }
                continue;
            }
            let head = run.ix.head(x);
            let parts = match head.node {
                Node::Conj(a, b) => Some([a, b]),
                _ => None,
            };
            for e in run
                .ix
                .told_of(head)
                .iter()
                .copied()
                .chain(parts.into_iter().flatten())
            {
                tick(1)?;
                if (e as usize) >= n || seen[e as usize] == stamp {
                    continue;
                }
                match run.ix.head(e).node {
                    Node::Fresh(_) | Node::Class(_) => emit(e),
                    Node::Conj(..) => (),
                    _ => continue,
                }
                seen[e as usize] = stamp;
                stack.push(e);
            }
        }
        Ok(())
    }
}
