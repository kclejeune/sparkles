//! Refresh only strata affected by an input change. A negative read is a
//! dependency in both directions. Losing a blocker can add a head even when
//! the positive body has no delta. Replaying the affected stratum from its
//! lower strata also removes unsupported cycles within it.
use super::{BuiltinKind, CHead, CRule, Limits, Origin, Slot, Triple};
use crate::budget::Held;
use crate::incremental::{AttemptedWork, Bound, Closure, Update, push_charged};

type Pattern = [Slot; 3];

fn overlaps(a: Pattern, b: Pattern) -> bool {
    a.into_iter()
        .zip(b)
        .all(|(l, r)| !matches!((l,r), (Slot::Const(x), Slot::Const(y)) if x != y))
}

fn heads(rules: &[CRule]) -> impl Iterator<Item = Pattern> + '_ {
    rules.iter().flat_map(|r| &r.head).filter_map(|h| match h {
        CHead::Triple(s, p, o) => Some([*s, *p, *o]),
        CHead::Action(..) => None, // rejected by incremental_blocker
    })
}

fn touches(rules: &[CRule], change: Pattern) -> bool {
    // A change of explicit status may expose a derivation of the same fact.
    heads(rules).any(|h| overlaps(h, change))
        || rules.iter().any(|r| {
            r.atoms.iter().any(|a| overlaps([a.s, a.p, a.o], change))
                || super::reads_lists(r)
                || r.builtins.iter().any(|b| {
                    matches!(b.kind, BuiltinKind::NoValue | BuiltinKind::RelAbsent)
                        && overlaps([b.args[0], b.args[1], Slot::Any], change)
                })
        })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn update(
    c: &mut Closure,
    rules: &[CRule],
    ends: &[usize],
    limits: &Limits,
    inserted: &[Triple],
    removed: &[Triple],
    moved: &[Triple],
    rebuild_relations: bool,
    controls: &crate::contract::ContractControls,
    attempted: &mut AttemptedWork,
) -> anyhow::Result<Update> {
    let start = std::time::Instant::now();
    let budget = &limits.budget;
    let bound = Bound::for_closure_carrying_with(
        c,
        budget,
        0,
        0,
        controls.max_deletion_visits,
        controls.max_deletion_held_bytes,
    );
    let mut out = Update::default();
    let result = (|| -> anyhow::Result<()> {
        if !moved.is_empty() && rules.iter().any(super::reads_lists) {
            crate::incremental::check_list_moves(c, moved, limits)?;
        }
        let stratum = |i: usize| &rules[if i == 0 { 0 } else { ends[i - 1] }..ends[i]];
        let _scratch = Held::try_new(budget, ends.len())?;
        let mut dirty = vec![false; ends.len()];
        for (i, d) in dirty.iter_mut().enumerate() {
            let rs = stratum(i);
            *d = rebuild_relations
                && heads(rs).any(|h| matches!(h[1], Slot::Const(p) if crate::ir::lower::is_key(p)));
            for (j, t) in inserted.iter().chain(removed).enumerate() {
                if j.is_multiple_of(32) && limits.stopped() {
                    return Err(limits.stop_error());
                }
                if touches(rs, t.map(Slot::Const)) {
                    *d = true;
                    break;
                }
            }
        }
        // Include other producers of an overlapping head, even in an earlier
        // stratum (for example a variable predicate or a variable rdf:type).
        loop {
            let mut changed = false;
            for i in 0..ends.len() {
                if limits.stopped() {
                    return Err(limits.stop_error());
                }
                if dirty[i] {
                    continue;
                }
                if (0..ends.len())
                    .any(|j| dirty[j] && heads(stratum(j)).any(|h| touches(stratum(i), h)))
                {
                    dirty[i] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut held = Held::new(budget);
        let g = &mut c.graph;
        if dirty.iter().any(|&d| d) {
            for row in g.offset()..g.len() {
                if row.is_multiple_of(32) && limits.stopped() {
                    return Err(limits.stop_error());
                }
                if !g.alive(row) || g.flagged(row) {
                    continue;
                }
                let t = g.triple(row);
                if dirty
                    .iter()
                    .enumerate()
                    .any(|(i, &d)| d && heads(stratum(i)).any(|h| overlaps(h, t.map(Slot::Const))))
                {
                    push_charged(&mut out.deleted, t, &mut held)?;
                    g.kill(&t)?;
                    bound.add(1)?;
                }
            }
        }
        out.held = Some(held);
        out.delete_micros = start.elapsed().as_micros() as u64;
        let insertion = std::time::Instant::now();
        out.added_from = g.len();
        g.set_relations();
        for (i, &d) in dirty.iter().enumerate() {
            if !d || stratum(i).is_empty() {
                continue;
            }
            let origin = Origin {
                record_base: ends[i] - stratum(i).len(),
                base_len: Some(out.added_from),
                iterations: out.iterations,
                lists: Some((c.terms.rdf_first, c.terms.rdf_rest)),
                ..Origin::default()
            };
            out.iterations =
                super::run_from(g, stratum(i), &c.terms, limits, None, None, origin)?.iterations;
        }
        out.deleted.retain(|t| g.position(t).is_none());
        out.insert_micros = insertion.elapsed().as_micros() as u64;
        Ok(())
    })();
    attempted.peak_bytes = attempted.peak_bytes.max(budget.peak() as u64);
    attempted.visited = bound.visits();
    attempted.max_visits = Some(bound.max_visits());
    attempted.held_beside = bound.peak_held();
    attempted.max_held = Some(bound.max_held());
    result?;
    out.visited = attempted.visited;
    out.max_visits = attempted.max_visits;
    out.held_beside = attempted.held_beside;
    out.max_held = attempted.max_held;
    Ok(out)
}
