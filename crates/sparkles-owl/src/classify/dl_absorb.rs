//! Guarded dispatch of Tier D's static rows (F24, guarded concept inclusions).
//!
//! A static row `A(x) ∧ B(x) → H` of [`super::dl_rules::DlIx::clauses`] is posted under
//! both of its body atoms in `by_body`, and a new premise of one atom visits the row
//! whether the context holds the other atom or not. An atom that many rows share with a
//! different rare partner each then pays for every row in every context that derives it.
//! The directory here groups the postings of such an atom by the other atom of the row, so
//! that one dispatch finds the partners the context holds and visits only their rows.
//!
//! The directory is a second way to read `by_body` and never replaces it. Both atoms keep
//! their posting, so a row still fires on whichever premise arrives last, and every other
//! reader of `by_body` sees the whole body. A dispatch skips a row only when the lookup
//! that the row's own handler makes would find no premise of the partner, and it hands the
//! rows it keeps to that handler in the order of `by_body` with the arriving premise
//! unchanged. A stopped lookup stops the dispatch as a stopped handler does.

use super::dl_rules::{AxClause, sort_polled};
use super::index::{BOTTOM, Ex, Halt, TOP};
use rustc_hash::FxHashMap;

/// The guarded dispatch of a new premise over x.
pub(super) const LOCAL: u8 = 1;
/// The guarded dispatch of a new premise of a ground atom.
pub(super) const GROUND: u8 = 2;
/// The normalization of the global role schema `⊤ ⊑ ∀r.¬A ⊔ H` as `∃r.A ⊑ H`.
pub(super) const ROLE: u8 = 4;
/// A directory for every atom with a guarded row, for the differential tests.
pub(super) const FORCE: u8 = 8;

/// The unsound one-way variant, in which an atom with a directory never looks for the
/// partners of its guarded rows. Only a test's limits can ask for it, and the tests use it
/// to show that they tell the two-way dispatch from the shortcut that loses a late premise.
#[cfg(test)]
pub(super) const ONE_WAY: u8 = 16;
/// A test's choice of the side that the lookup over x reads from, the directory's or the
/// context's, in place of the choice by their sizes, so that the tests take both.
#[cfg(test)]
pub(super) const FROM_VIEW: u8 = 32;
#[cfg(test)]
pub(super) const FROM_CONTEXT: u8 = 64;

/// What a run takes unless a test or the diagnostic variable says otherwise.
pub(super) const DEFAULT: u8 = LOCAL | GROUND | ROLE;

/// The guarded rows below which an atom keeps its plain posting, where a second lookup
/// would cost more than the visits it saves.
const MIN_ROWS: usize = 8;

/// The most partners with a premise that one dispatch merges. A context that holds more
/// takes the plain posting, which visits the same rows.
pub(super) const PRESENT: usize = 16;

/// The mode of the process: [`DEFAULT`], or the bits of the diagnostic variable
/// `SPARKLES_DL_ABSORB`, which the measurements of one build use to compare the arms.
pub(super) fn process_mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        std::env::var("SPARKLES_DL_ABSORB")
            .ok()
            .and_then(|v| v.parse::<u8>().ok())
            .map_or(DEFAULT, |bits| bits & (LOCAL | GROUND | ROLE | FORCE))
    })
}

/// The other body atom of row `id` for a premise of `d`, when the row is guarded: a
/// static row with exactly two different body atoms, neither of them `owl:Thing` or
/// `owl:Nothing`. The posting past the clause table, of the datatype theory, is not.
#[inline]
fn partner(clauses: &[AxClause], id: u32, d: Ex) -> Option<Ex> {
    let (body, _) = clauses.get(id as usize)?;
    let &[a, b] = &body[..] else {
        return None;
    };
    if a == b || a == TOP || b == TOP || a == BOTTOM || b == BOTTOM {
        return None;
    }
    if a == d {
        Some(b)
    } else if b == d {
        Some(a)
    } else {
        None
    }
}

/// The directory: for each atom with enough guarded rows, its postings grouped by the
/// row's other atom, and the postings that are not guarded.
#[derive(Default, Debug)]
pub(super) struct GuardIx {
    /// the atoms, ascending, each with its first group and its first plain posting, and
    /// one entry past the last atom that ends its lists
    atoms: Vec<(Ex, u32, u32)>,
    /// the groups of each atom, ascending by partner, each with its first row, and one
    /// entry past the last group that ends its rows
    groups: Vec<(Ex, u32)>,
    /// the guarded rows of each group, ascending
    rows: Vec<u32>,
    /// the postings of each atom that are not guarded, ascending
    rest: Vec<u32>,
}

/// The directory of one atom.
#[derive(Clone, Copy)]
pub(super) struct View<'a> {
    /// the atom's groups and the entry after them
    groups: &'a [(Ex, u32)],
    rows: &'a [u32],
    rest: &'a [u32],
}

impl GuardIx {
    /// Whether some atom of `by_body` has enough guarded rows for a directory, which
    /// decides before any admission whether a run builds one.
    pub(super) fn wanted(
        clauses: &[AxClause],
        by_body: &FxHashMap<Ex, Vec<u32>>,
        force: bool,
        tick: &mut impl FnMut(usize) -> Result<(), Halt>,
    ) -> Result<bool, Halt> {
        let min_rows = if force { 1 } else { MIN_ROWS };
        for (&d, ids) in by_body {
            if ids.len() < min_rows {
                continue;
            }
            let mut n = 0usize;
            for &id in ids {
                tick(1)?;
                if partner(clauses, id, d).is_some() {
                    n += 1;
                    if n >= min_rows {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Builds the directory of `by_body`, `None` when no atom has enough guarded rows.
    /// The first pass sizes the lists, `admit(bytes, true)` takes them with the scratch of
    /// the widest atom before anything is allocated, and `admit(bytes, false)` gives the
    /// scratch back. The retained bytes are [`GuardIx::bytes`].
    pub(super) fn build(
        clauses: &[AxClause],
        by_body: &FxHashMap<Ex, Vec<u32>>,
        force: bool,
        tick: &mut impl FnMut(usize) -> Result<(), Halt>,
        admit: &mut impl FnMut(usize, bool) -> Result<(), Halt>,
    ) -> Result<Option<GuardIx>, Halt> {
        let min_rows = if force { 1 } else { MIN_ROWS };
        let over = || Halt::Memory(usize::MAX);
        let guarded = |d: Ex, ids: &[u32], tick: &mut dyn FnMut(usize) -> Result<(), Halt>| {
            let mut n = 0usize;
            for &id in ids {
                tick(1)?;
                if partner(clauses, id, d).is_some() {
                    n += 1;
                }
            }
            Ok::<usize, Halt>(n)
        };
        let (mut atoms_n, mut rows_n, mut rest_n, mut widest) = (0usize, 0usize, 0usize, 0usize);
        for (&d, ids) in by_body {
            let n = guarded(d, ids, tick)?;
            if n >= min_rows {
                atoms_n += 1;
                rows_n = rows_n.checked_add(n).ok_or_else(over)?;
                rest_n = rest_n.checked_add(ids.len() - n).ok_or_else(over)?;
                widest = widest.max(n);
            }
        }
        if atoms_n == 0 {
            return Ok(None);
        }
        let bytes = |n: usize, size: usize| n.checked_mul(size).ok_or_else(over);
        let atoms_cap = atoms_n.checked_add(1).ok_or_else(over)?;
        let groups_cap = rows_n.checked_add(1).ok_or_else(over)?;
        let retained = bytes(atoms_cap, size_of::<(Ex, u32, u32)>())?
            .checked_add(bytes(groups_cap, size_of::<(Ex, u32)>())?)
            .and_then(|b| b.checked_add(bytes(rows_n, size_of::<u32>()).ok()?))
            .and_then(|b| b.checked_add(bytes(rest_n, size_of::<u32>()).ok()?))
            .ok_or_else(over)?;
        let scratch = bytes(widest, size_of::<(Ex, u32)>())?;
        if u32::try_from(groups_cap).is_err() || u32::try_from(rest_n).is_err() {
            return Err(over());
        }
        admit(retained.checked_add(scratch).ok_or_else(over)?, true)?;
        let mut g = GuardIx {
            atoms: Vec::with_capacity(atoms_cap),
            groups: Vec::with_capacity(groups_cap),
            rows: Vec::with_capacity(rows_n),
            rest: Vec::with_capacity(rest_n),
        };
        for (&d, ids) in by_body {
            if guarded(d, ids, tick)? >= min_rows {
                g.atoms.push((d, 0, 0));
            }
        }
        // the map's order decides nothing: the atoms are sorted before any list is made
        sort_polled(&mut g.atoms, tick)?;
        let mut pairs: Vec<(Ex, u32)> = Vec::with_capacity(widest);
        for at in 0..g.atoms.len() {
            let d = g.atoms[at].0;
            g.atoms[at] = (d, g.groups.len() as u32, g.rest.len() as u32);
            pairs.clear();
            let ids = &by_body[&d];
            debug_assert!(ids.windows(2).all(|w| w[0] < w[1]));
            for &id in ids {
                tick(1)?;
                match partner(clauses, id, d) {
                    Some(p) => pairs.push((p, id)),
                    None => g.rest.push(id),
                }
            }
            sort_polled(&mut pairs, tick)?;
            let mut last = None;
            for &(p, id) in &pairs {
                tick(1)?;
                if last != Some(p) {
                    g.groups.push((p, g.rows.len() as u32));
                    last = Some(p);
                }
                g.rows.push(id);
            }
        }
        g.atoms
            .push((Ex::MAX, g.groups.len() as u32, g.rest.len() as u32));
        g.groups.push((Ex::MAX, g.rows.len() as u32));
        drop(pairs);
        admit(scratch, false)?;
        debug_assert_eq!(g.bytes(), retained);
        Ok(Some(g))
    }

    /// The directory of atom `d`, if it has one.
    #[inline]
    pub(super) fn of(&self, d: Ex) -> Option<View<'_>> {
        let last = self.atoms.len().checked_sub(1)?;
        let at = self.atoms[..last]
            .binary_search_by_key(&d, |&(a, ..)| a)
            .ok()?;
        let (_, g0, r0) = self.atoms[at];
        let (_, g1, r1) = self.atoms[at + 1];
        Some(View {
            groups: &self.groups[g0 as usize..=g1 as usize],
            rows: &self.rows,
            rest: &self.rest[r0 as usize..r1 as usize],
        })
    }

    /// The bytes the lists hold, at their capacity.
    pub(super) fn bytes(&self) -> usize {
        self.atoms.capacity() * size_of::<(Ex, u32, u32)>()
            + self.groups.capacity() * size_of::<(Ex, u32)>()
            + self.rows.capacity() * size_of::<u32>()
            + self.rest.capacity() * size_of::<u32>()
    }

    /// The bytes the lists' entries take.
    pub(super) fn logical_bytes(&self) -> usize {
        self.atoms.len() * size_of::<(Ex, u32, u32)>()
            + self.groups.len() * size_of::<(Ex, u32)>()
            + self.rows.len() * size_of::<u32>()
            + self.rest.len() * size_of::<u32>()
    }
}

impl<'a> View<'a> {
    /// The number of groups, one for each partner.
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.groups.len() - 1
    }

    /// The partner of group `g`.
    #[inline]
    pub(super) fn partner(&self, g: usize) -> Ex {
        self.groups[g].0
    }

    /// The group of partner `p`, if a guarded row of the atom has it.
    #[inline]
    pub(super) fn find(&self, p: Ex) -> Option<usize> {
        self.groups[..self.len()]
            .binary_search_by_key(&p, |&(a, _)| a)
            .ok()
    }

    /// The guarded rows of group `g`, ascending.
    #[inline]
    pub(super) fn rows_of(&self, g: usize) -> &'a [u32] {
        &self.rows[self.groups[g].1 as usize..self.groups[g + 1].1 as usize]
    }

    /// The postings that are not guarded, ascending.
    #[cfg(test)]
    pub(super) fn rest(&self) -> &'a [u32] {
        self.rest
    }

    /// Visits the postings that are not guarded and the rows of the groups `present`, at
    /// most [`PRESENT`] of them in any order, in ascending order of id, which is the order
    /// of the atom's posting in `by_body`. False once `f` answers false.
    pub(super) fn merge(&self, present: &[u32], mut f: impl FnMut(u32) -> bool) -> bool {
        debug_assert!(present.len() <= PRESENT);
        let mut lists: [&[u32]; PRESENT] = [&[]; PRESENT];
        for (slot, &g) in lists.iter_mut().zip(present) {
            *slot = self.rows_of(g as usize);
        }
        let lists = &mut lists[..present.len()];
        let mut rest = self.rest;
        loop {
            // the least next id of the plain postings and the present groups
            let mut best: Option<(u32, usize)> = rest.first().map(|&id| (id, usize::MAX));
            for (k, list) in lists.iter().enumerate() {
                if let Some(&id) = list.first()
                    && best.is_none_or(|(b, _)| id < b)
                {
                    best = Some((id, k));
                }
            }
            let Some((id, k)) = best else {
                return true;
            };
            if k == usize::MAX {
                rest = &rest[1..];
            } else {
                lists[k] = &lists[k][1..];
            }
            if !f(id) {
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clause(body: &[Ex], head: &[Ex]) -> AxClause {
        (body.into(), head.into())
    }

    fn postings(clauses: &[AxClause], extra: &[(Ex, u32)]) -> FxHashMap<Ex, Vec<u32>> {
        let mut by_body: FxHashMap<Ex, Vec<u32>> = FxHashMap::default();
        for (id, (body, _)) in clauses.iter().enumerate() {
            for &a in body.iter() {
                by_body.entry(a).or_default().push(id as u32);
            }
        }
        for &(a, id) in extra {
            by_body.entry(a).or_default().push(id);
        }
        by_body
    }

    fn build(
        clauses: &[AxClause],
        by_body: &FxHashMap<Ex, Vec<u32>>,
        force: bool,
    ) -> Option<GuardIx> {
        GuardIx::build(clauses, by_body, force, &mut |_| Ok(()), &mut |_, _| Ok(())).unwrap()
    }

    /// The rows of an atom that a dispatch visits when the context holds `held`.
    fn visited(g: &GuardIx, d: Ex, held: &[Ex]) -> Vec<u32> {
        let view = g.of(d).unwrap();
        let present: Vec<u32> = held
            .iter()
            .filter_map(|&p| view.find(p).map(|i| i as u32))
            .collect();
        let mut out = Vec::new();
        assert!(view.merge(&present, |id| {
            out.push(id);
            true
        }));
        out
    }

    #[test]
    fn groups_keep_every_posting_in_posting_order() {
        // atom 10 is common: rows with partners 20, 21, 20 again, a row of three atoms, a
        // unit-body row and the posting of the datatype theory past the table
        let clauses = vec![
            clause(&[10, 20], &[30, 31]),
            clause(&[10, 21], &[32, 33]),
            clause(&[10, 11, 22], &[34, 35]),
            clause(&[10, 20], &[36, 37]),
            clause(&[10], &[38, 39]),
            clause(&[5, 10], &[40, 41]),
        ];
        let theory = clauses.len() as u32;
        let by_body = postings(&clauses, &[(10, theory)]);
        assert!(build(&clauses, &by_body, false).is_none());
        let g = build(&clauses, &by_body, true).unwrap();
        let view = g.of(10).unwrap();
        assert_eq!(view.len(), 3);
        assert_eq!(
            (0..3).map(|i| view.partner(i)).collect::<Vec<_>>(),
            [5, 20, 21]
        );
        assert_eq!(view.rows_of(view.find(20).unwrap()), [0, 3]);
        assert_eq!(view.rest(), [2, 4, theory]);
        // nothing held: only the plain postings
        assert_eq!(visited(&g, 10, &[]), [2, 4, theory]);
        // every partner held: the whole posting in its order
        assert_eq!(visited(&g, 10, &[21, 5, 20]), by_body[&10]);
        assert_eq!(visited(&g, 10, &[20]), [0, 2, 3, 4, theory]);
        assert_eq!(visited(&g, 10, &[21, 99]), [1, 2, 4, theory]);
        // the rare atoms have their own directories under force, with atom 10 as the
        // partner, so a row fires on whichever premise arrives last
        assert_eq!(visited(&g, 20, &[10]), [0, 3]);
        assert_eq!(visited(&g, 20, &[]), [] as [u32; 0]);
        assert_eq!(visited(&g, 5, &[10]), [5]);
        // the atoms of the row with three body atoms have no guarded row
        assert!(g.of(11).is_none() && g.of(22).is_none());
    }

    #[test]
    fn rows_with_top_bottom_or_one_atom_are_never_guarded() {
        let clauses = vec![
            clause(&[TOP], &[30, 31]),
            clause(&[TOP, 10], &[30, 31]),
            clause(&[BOTTOM, 10], &[30, 31]),
            clause(&[10, 10], &[30, 31]),
            clause(&[10], &[30, 31]),
        ];
        let by_body = postings(&clauses, &[]);
        assert!(build(&clauses, &by_body, true).is_none());
    }

    #[test]
    fn the_threshold_keeps_small_postings_plain_and_bytes_are_exact() {
        let mut clauses = Vec::new();
        for i in 0..MIN_ROWS as Ex {
            clauses.push(clause(&[10, 100 + i], &[200, 201]));
        }
        let by_body = postings(&clauses, &[]);
        let mut grown = 0usize;
        let mut released = 0usize;
        let g = GuardIx::build(
            &clauses,
            &by_body,
            false,
            &mut |_| Ok(()),
            &mut |b, grow| {
                if grow {
                    grown += b;
                } else {
                    released += b;
                }
                Ok(())
            },
        )
        .unwrap()
        .unwrap();
        // only the common atom qualifies, and the admission covers the retained lists
        // and the scratch of the widest atom, which it gives back
        assert!(g.of(10).is_some() && g.of(100).is_none());
        assert_eq!(grown - released, g.bytes());
        assert_eq!(released, MIN_ROWS * size_of::<(Ex, u32)>());
        assert!(g.logical_bytes() <= g.bytes());
        clauses.pop();
        let by_body = postings(&clauses, &[]);
        assert!(build(&clauses, &by_body, false).is_none());
    }

    #[test]
    fn a_refused_admission_allocates_nothing_and_a_stop_ends_the_build() {
        let clauses: Vec<AxClause> = (0..32)
            .map(|i| clause(&[10, 100 + i], &[200, 201]))
            .collect();
        let by_body = postings(&clauses, &[]);
        let refused = GuardIx::build(&clauses, &by_body, false, &mut |_| Ok(()), &mut |b, _| {
            Err(Halt::Memory(b))
        });
        assert!(matches!(refused, Err(Halt::Memory(b)) if b > 0));
        let mut ticks = 0usize;
        let stopped = GuardIx::build(
            &clauses,
            &by_body,
            false,
            &mut |n| {
                ticks += n;
                if ticks > 40 {
                    Err(Halt::Stopped)
                } else {
                    Ok(())
                }
            },
            &mut |_, _| Ok(()),
        );
        assert!(matches!(stopped, Err(Halt::Stopped)));
    }

    #[test]
    fn the_merge_is_the_posting_order_for_any_order_of_the_present_groups() {
        // 40 partners with interleaved rows, of which a context holds up to PRESENT
        let mut clauses = Vec::new();
        for round in 0..3 {
            for p in 0..40 {
                clauses.push(clause(&[10, 100 + (p * 7 + round) % 40], &[200, 201]));
            }
            clauses.push(clause(&[10], &[202, 203]));
        }
        let by_body = postings(&clauses, &[]);
        let g = build(&clauses, &by_body, false).unwrap();
        let held: Vec<Ex> = (0..PRESENT as Ex).map(|i| 100 + (i * 11) % 40).collect();
        let want: Vec<u32> = by_body[&10]
            .iter()
            .copied()
            .filter(|&id| {
                let body = &clauses[id as usize].0;
                body.len() == 1 || held.contains(&body[1])
            })
            .collect();
        assert_eq!(visited(&g, 10, &held), want);
        let mut reversed = held.clone();
        reversed.reverse();
        assert_eq!(visited(&g, 10, &reversed), want);
        // a visit that answers false ends the merge at that row
        let view = g.of(10).unwrap();
        let mut seen = 0usize;
        assert!(!view.merge(&[], |_| {
            seen += 1;
            seen < 2
        }));
        assert_eq!(seen, 2);
    }
}
