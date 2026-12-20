//! Check the packed first derivation and any alternative F13 supports in the
//! retained closure. No derivation is copied into the caller's view.
use super::ProofSlot;
use crate::budget::{Budget, Held};
use crate::graph::Triple;
use crate::incremental::{insert_set_charged, push_charged, reserve_map_charged};
use rustc_hash::{FxHashMap, FxHashSet};
use sparkles_core::Result;
use sparkles_core::access::triples::support::{Supports, Visit};
use sparkles_core::access::{GraphAccess, GuardSnapshot, Preparation, SnapshotContentKey};
use sparkles_core::id::{Id, Tag};
use sparkles_core::index::{Key, Perm};

impl Supports for ProofSlot {
    fn with_proofs(
        &self,
        key: SnapshotContentKey,
        access: &GraphAccess,
        hidden: &[Key],
        prep: &Preparation,
        visit: &mut Visit<'_>,
    ) -> Result<()> {
        self.check_proofs(key, access, hidden, None, prep, visit)
    }

    fn with_reviewed_proofs(
        &self,
        key: SnapshotContentKey,
        access: &GraphAccess,
        hidden: &[Key],
        outputs: &[Id],
        prep: &Preparation,
        visit: &mut Visit<'_>,
    ) -> Result<()> {
        self.check_proofs(key, access, hidden, Some(outputs), prep, visit)
    }
}

impl ProofSlot {
    fn check_proofs(
        &self,
        key: SnapshotContentKey,
        access: &GraphAccess,
        hidden: &[Key],
        reviewed: Option<&[Id]>,
        prep: &Preparation,
        visit: &mut Visit<'_>,
    ) -> Result<()> {
        let slot = loop {
            prep.check()?;
            if let Some(slot) = self.try_lock_for(std::time::Duration::from_millis(5)) {
                break slot;
            }
        };
        let Some(k) = slot.kept.as_ref().filter(|k| {
            GuardSnapshot::new(&k.snap).content_key() == Some(key) && k.commit == k.snap.commit
        }) else {
            return visit(&mut |_| Ok(false));
        };
        let c = &k.closure;
        let Some(base) = c.graph.base() else {
            return visit(&mut |_| Ok(false));
        };
        let budget = Budget::with_parent(None, Some(prep.memory_parent()?));
        let mut held = Held::new(&budget);
        let oom = |e| crate::query::memory_error(e, "inference support");
        let mut inputs = Vec::new();
        for g in base.iter_graph_ids() {
            prep.check()?;
            if reviewed.is_some_and(|outputs| !outputs.contains(&g)) {
                continue;
            }
            let allowed = if g == Id::DEFAULT_GRAPH {
                access.read.default_graph()
            } else {
                prep.with_term(&k.snap, g, |name| match name {
                    Some(term) => prep.allows(&access.read, Some(term)),
                    None => Ok(false),
                })?
            };
            if allowed {
                push_charged(&mut inputs, g, &mut held).map_err(oom)?;
            }
        }
        let asserted = |[s, p, o]: Triple| -> Result<bool> {
            if [s, p, o].iter().any(|&id| Id(id).tag() == Tag::Local) {
                return Ok(false);
            }
            for &g in &inputs {
                if hidden.binary_search(&[s, p, o, g.0]).is_err()
                    && prep.contains(&k.snap, &[Id(s), Id(p), Id(o), g])?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        // SWRL clauses are compiled from asserted RDF. Their flattened
        // witnesses contain only body facts, so they cannot distinguish a
        // hidden rule (including a ground rule) anywhere in a derivation.
        // When the program isn't wholly visible, use only compact proofs
        // that never traverse a data-sourced rule.
        let visible_program = (hidden.is_empty()
            && base.iter_graph_ids().all(|g| inputs.contains(&g)))
            || crate::swrl::visit_sources(
                base,
                &c.terms,
                &budget,
                &|| Ok(prep.check()?),
                |fact, _, _, _| Ok(asserted(fact)?),
            )
            .map_err(|e| crate::query::session_compile_error(e, "SWRL support"))?;
        let witnesses = k.witnesses.as_ref().filter(|_| visible_program);
        let mut denied = FxHashSet::default();
        let mut affected = FxHashSet::default();
        if let Some(w) = witnesses {
            // Start at hidden assertions. A second copy of a triple in a
            // visible input graph is an independent leaf of the union.
            let mut hide = |fact: Triple| -> Result<()> {
                if let Some(key) = w.asserted_key(&fact)
                    && !denied.contains(&key)
                    && !asserted(fact)?
                {
                    insert_set_charged(&mut denied, key, &mut held).map_err(oom)?;
                    for i in w.affected(&key) {
                        prep.check()?;
                        insert_set_charged(&mut affected, i, &mut held).map_err(oom)?;
                    }
                }
                Ok(())
            };
            for &[s, p, o, g] in hidden {
                prep.check()?;
                if inputs.contains(&Id(g)) {
                    hide([s, p, o])?;
                }
            }
            for g in base.iter_graph_ids().filter(|g| !inputs.contains(g)) {
                prep.scan(&k.snap, Perm::Gspo, &[g.0], |[s, p, o, _]| {
                    hide([s.0, p.0, o.0])?;
                    Ok(true)
                })?;
            }
        }
        let witnessed = |t: &Triple| witnesses.is_some_and(|w| w.supported(t, &denied, &affected));
        let mut known = FxHashMap::default();
        let mut pending = Vec::new();
        visit(&mut |root| {
            // A compact record must not bypass C25 truncation, including
            // when the record happens to name a visible first derivation.
            let truncated = |t: &Triple| {
                reviewed.is_some() && k.witnesses.as_ref().is_some_and(|w| w.truncated(t))
            };
            if truncated(&root) {
                return Ok(false);
            }
            if witnessed(&root) {
                return Ok(true);
            }
            push_charged(&mut pending, (root, false), &mut held).map_err(oom)?;
            while let Some((fact, expanded)) = pending.pop() {
                prep.check()?;
                if expanded {
                    if let Some((schema, values)) = c.graph.record(&fact) {
                        let visible = crate::tier::records::premises(schema, values)
                            .all(|p| known.get(&p) == Some(&true));
                        known.insert(fact, visible);
                    }
                    continue;
                }
                if known.contains_key(&fact) {
                    continue;
                }
                reserve_map_charged(&mut known, &fact, &mut held).map_err(oom)?;
                // A back edge cannot prove itself. Leave it false until every
                // premise has an independent proof.
                known.insert(fact, false);
                if truncated(&fact) {
                    continue;
                }
                if witnessed(&fact) {
                    known.insert(fact, true);
                } else if let Some(row) = c.graph.position(&fact) {
                    if c.graph.alive(row)
                        && !c.flagged(row)
                        && let Some((schema, values)) = c.graph.record(&fact)
                        && (visible_program || !schema.name.starts_with(crate::swrl::RULE_PREFIX))
                    {
                        push_charged(&mut pending, (fact, true), &mut held).map_err(oom)?;
                        for premise in crate::tier::records::premises(schema, values) {
                            push_charged(&mut pending, (premise, false), &mut held).map_err(oom)?;
                        }
                    }
                } else {
                    known.insert(fact, asserted(fact)?);
                }
            }
            Ok(known[&root])
        })
    }
}
