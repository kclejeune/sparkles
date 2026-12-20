//! Streaming permission readers. Existing unlimited scan paths remain unchanged.
use super::*;
use crate::access::Preparation;
use std::cell::Cell;

impl Snapshot {
    pub(crate) fn scan_prepared<E: From<Error>>(
        &self,
        perm: Perm,
        prefix: &[u64],
        preparation: &Preparation,
        each: impl FnMut([Id; 4]) -> std::result::Result<bool, E>,
    ) -> std::result::Result<(), E> {
        self.scan_prepared_range_inner::<E, false>(
            perm,
            pad(prefix, 0),
            pad(prefix, u64::MAX),
            preparation,
            each,
        )
    }

    pub(crate) fn scan_prepared_range<E: From<Error>>(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        preparation: &Preparation,
        each: impl FnMut([Id; 4]) -> std::result::Result<bool, E>,
    ) -> std::result::Result<(), E> {
        self.scan_prepared_range_inner::<E, false>(perm, lo, hi, preparation, each)
    }

    /// Exact number of quads with a key prefix under `preparation`, returning both the
    /// count and the base-index selection work performed.
    pub(crate) fn count_prepared_with_work(
        &self,
        perm: Perm,
        prefix: &[u64],
        preparation: &Preparation,
    ) -> Result<(u64, crate::index::PreparedCountWork)> {
        preparation.check()?;
        let (base, work) = if prefix.is_empty() {
            (
                self.perm(perm).rows,
                crate::index::PreparedCountWork {
                    count_calls: 1,
                    ..crate::index::PreparedCountWork::default()
                },
            )
        } else {
            self.perm(perm).count_between_prepared_with_work(
                &self.cache,
                &pad(prefix, 0),
                &pad(prefix, u64::MAX),
                preparation,
            )?
        };
        let base = if let Some(layer) = self.derived_layer() {
            base + layer.range_count(perm, pad(prefix, 0), pad(prefix, u64::MAX), &|| {
                preparation.check()
            })?
        } else {
            base
        };
        let pi = perm.index();
        let ins = Delta::count_prefix(&self.delta.ins[pi], prefix);
        let del = Delta::count_prefix(&self.delta.del[pi], prefix);
        preparation.check()?;
        Ok(((base + ins).saturating_sub(del), work))
    }

    /// Exact point lookup of a quad under `preparation` controls and memory reservation.
    pub(crate) fn contains_prepared(
        &self,
        quad: &[Id; 4],
        preparation: &Preparation,
    ) -> Result<bool> {
        preparation.check()?;
        let k = Perm::Spo.to_key(quad);
        if let Some(layer) = self.derived_layer()
            && layer.graph() == quad[3]
        {
            return Ok(layer.range_count(Perm::Spo, k, k, &|| preparation.check())? != 0);
        }
        let pi = Perm::Spo.index();
        if self.delta.ins[pi].contains(&k) {
            return Ok(true);
        }
        if self.delta.del[pi].contains(&k) {
            return Ok(false);
        }
        self.perm(Perm::Spo)
            .contains_prepared(&self.cache, &k, preparation)
    }

    /// Check one visible graph without scanning past its first surviving quad.
    pub(crate) fn graph_exists_prepared(&self, id: Id, preparation: &Preparation) -> Result<bool> {
        let mut exists = false;
        self.scan_prepared::<Error>(Perm::Gspo, &[id.0], preparation, |_| {
            exists = true;
            Ok(false)
        })?;
        Ok(exists)
    }

    /// Visit each visible graph with live quads once in GSPO order. Once a live
    /// quad proves existence, seek past that graph in the base and delta.
    pub(crate) fn scan_graph_ids_prepared(
        &self,
        preparation: &Preparation,
        mut each: impl FnMut(Id) -> Result<()>,
    ) -> Result<()> {
        self.scan_prepared_range_inner::<Error, true>(
            Perm::Gspo,
            pad(&[], 0),
            pad(&[], u64::MAX),
            preparation,
            |quad| {
                each(quad[crate::index::G])?;
                Ok(true)
            },
        )
    }

    fn scan_prepared_range_inner<E: From<Error>, const DISTINCT_FIRST: bool>(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        preparation: &Preparation,
        mut each: impl FnMut([Id; 4]) -> std::result::Result<bool, E>,
    ) -> std::result::Result<(), E> {
        preparation.check()?;
        if lo > hi {
            return Ok(());
        }
        // Retain the prepared reader's per-block reservations. Merge only
        // one virtual key at a time, skipping whole graphs for enumeration.
        if let Some(layer) = self.derived_layer() {
            let check = crate::budgeted::FnControl(|| preparation.check());
            let mut next = layer.seek(perm, lo, hi, &check)?;
            let mut through = |base: Option<[Id; 4]>| -> std::result::Result<bool, E> {
                let bound = base.map(|q| perm.to_key(&q));
                while let Some(mut k) = next
                    && bound.is_none_or(|b| k < b)
                {
                    if !each(perm.to_quad(&k))? {
                        return Ok(false);
                    }
                    if DISTINCT_FIRST {
                        k[1..].fill(u64::MAX);
                    }
                    next = match derived::successor(k) {
                        Some(start) if start <= hi => layer.seek(perm, start, hi, &check)?,
                        _ => None,
                    };
                }
                match base {
                    Some(q) => each(q),
                    None => Ok(true),
                }
            };
            let mut stopped = false;
            self.scan_prepared_assertions::<E, DISTINCT_FIRST>(perm, lo, hi, preparation, |q| {
                stopped = !through(Some(q))?;
                Ok(!stopped)
            })?;
            if !stopped {
                through(None)?;
            }
            return Ok(());
        }
        self.scan_prepared_assertions::<E, DISTINCT_FIRST>(perm, lo, hi, preparation, each)
    }

    fn scan_prepared_assertions<'a, E: From<Error>, const DISTINCT_FIRST: bool>(
        &'a self,
        perm: Perm,
        lo: Key,
        hi: Key,
        preparation: &Preparation,
        mut each: impl FnMut([Id; 4]) -> std::result::Result<bool, E>,
    ) -> std::result::Result<(), E> {
        let pi = perm.index();
        let (inserts, deletes) = (&self.delta.ins[pi], &self.delta.del[pi]);
        let mut inserted = Delta::key_range(inserts, lo, hi).peekable();
        let mut deleted = Delta::key_range(deletes, lo, hi).peekable();
        let seen = Cell::new(None);
        let mut visit = |key: &Key,
                         inserted: &mut std::iter::Peekable<keyset::Iter<'a>>,
                         deleted: &mut std::iter::Peekable<keyset::Iter<'a>>|
         -> std::result::Result<bool, E> {
            if !each(perm.to_quad(key))? {
                return Ok(false);
            }
            if DISTINCT_FIRST {
                let first = key[0];
                seen.set(Some(first));
                let Some(next) = first.checked_add(1) else {
                    return Ok(false);
                };
                let lower = [next, 0, 0, 0];
                if inserted.peek().is_some_and(|k| k[0] == first) {
                    *inserted = Delta::key_range(inserts, lower, hi).peekable();
                }
                if deleted.peek().is_some_and(|k| k[0] <= first) {
                    *deleted = Delta::key_range(deletes, lower, hi).peekable();
                }
            }
            Ok(true)
        };
        let mut stop = false;
        let mut work = 0u64;
        self.perm(perm).for_each_prepared::<E, DISTINCT_FIRST>(
            &self.cache,
            &lo,
            &hi,
            preparation,
            |first| seen.get().is_some_and(|seen| first <= seen),
            |block, start, end| -> std::result::Result<bool, E> {
                let mut row = start;
                while row < end {
                    preparation.check()?;
                    if DISTINCT_FIRST
                        && let Some(first) = seen.get()
                        && block.cols[0][row] <= first
                    {
                        row += block.cols[0][row..end].partition_point(|&value| value <= first);
                        continue;
                    }
                    work += 1;
                    if work.is_multiple_of(1024) {
                        preparation.stage("scanning permission rows")?;
                    }
                    let base = block.key(row);
                    while inserted.peek().is_some_and(|key| **key <= base) {
                        preparation.check()?;
                        let key = inserted.next().expect("peeked insertion");
                        if !visit(key, &mut inserted, &mut deleted)? {
                            stop = true;
                            return Ok(false);
                        }
                    }
                    if DISTINCT_FIRST && seen.get() == Some(base[0]) {
                        continue;
                    }
                    // Deleted runs must poll even when no visible row is emitted.
                    while deleted.peek().is_some_and(|key| **key < base) {
                        preparation.check()?;
                        deleted.next();
                    }
                    if deleted.peek().is_some_and(|key| **key == base) {
                        deleted.next();
                    } else if !visit(&base, &mut inserted, &mut deleted)? {
                        stop = true;
                        return Ok(false);
                    }
                    row += 1;
                }
                Ok(true)
            },
        )?;
        if !stop {
            while let Some(key) = inserted.next() {
                preparation.check()?;
                work += 1;
                if work.is_multiple_of(1024) {
                    preparation.stage("scanning permission rows")?;
                }
                if !visit(key, &mut inserted, &mut deleted)? {
                    break;
                }
            }
        }
        preparation.check().map_err(E::from)
    }
}
