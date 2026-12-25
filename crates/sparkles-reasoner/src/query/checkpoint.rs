//! Demand tables have a second, unfiltered form. An exact F13 pass needs
//! intermediate facts, including magic predicates, that never reach a query.
//! Keep them under the same LRU and lease as other tables. Only the old anchor
//! pins delta roots. Losing either entry turns maintenance into a cold demand.
use super::*;
use crate::incremental::{Closure, push_charged};
use std::hash::{Hash, Hasher};

impl Session {
    fn stage_rules(&self) -> &[CRule] {
        if self.compact {
            self.compiled.rules()
        } else {
            &self.program.as_ref().expect("prepared").stages[0].rules
        }
    }

    /// The specialized rules and all rows preceding this run (including
    /// lower strata and seeds) must still agree. In particular, an id for a
    /// local constant may now name a different term or have become stored.
    pub(super) fn checkpoint_key(&mut self, start: u32) -> Result<Option<tables::Key>> {
        let Some(view) = self.view.as_ref().or_else(|| {
            (self.by_id && !self.rewrite_linear)
                .then_some(self.schema_view.as_ref())
                .flatten()
        }) else {
            return Ok(None);
        };
        let g = self.graph.as_ref().expect("prepared");
        if self.anchored
            // Copying the current stage into a private F13 candidate needs
            // room beside the active session. Under pressure reserve the
            // remaining allowance for evaluation and explanation instead.
            || self.budget.available() < self.budget.used()
            || self.graphs.is_empty()
            || self.added_facts
            || self.snap.has_mask()
            || tables::capacity() == 0
            || self.compact_done
            || g.dead_rows() != 0
            || g.tier().records.is_some()
            || self.compiled.relations().is_some_and(|r| !r.is_empty())
            || start != g.offset() && !self.equality_cacheable
        {
            return Ok(None);
        }
        let rules = self.stage_rules();
        let mut hash = rustc_hash::FxHasher::default();
        let term = |id: u64, hash: &mut rustc_hash::FxHasher| {
            id.hash(hash);
            if Id(id).tag() == Tag::Local {
                match self.terms.local_ref(id) {
                    Some(LocalTerm::Key(key)) => key.hash(hash),
                    Some(LocalTerm::BNode)
                        if self.hidden.contains(&id)
                            || self.program.as_ref().is_some_and(|p| p.dummy == id) => {}
                    _ => return false,
                }
            }
            true
        };
        self.compact.hash(&mut hash);
        self.rewrite_linear.hash(&mut hash);
        for rule in rules {
            (self.stop)()?;
            rule.name.hash(&mut hash);
            rule.nvars.hash(&mut hash);
            if engine::reads_lists(rule)
                || rule.builtins.iter().any(|b| {
                    use crate::builtins::BuiltinKind::*;
                    !b.outputs.is_empty()
                        || matches!(b.kind, NoValue | RelAbsent | Now | MakeTemp | MakeSkolem)
                })
            {
                return Ok(None);
            }
            let mut slots = |args: &[Slot]| {
                args.hash(&mut hash);
                args.iter().all(|s| match s {
                    Slot::Const(c) => term(*c, &mut hash),
                    _ => true,
                })
            };
            for a in &rule.atoms {
                if !slots(&[a.s, a.p, a.o]) {
                    return Ok(None);
                }
            }
            for head in &rule.head {
                let CHead::Triple(s, p, o) = head else {
                    return Ok(None);
                };
                if !slots(&[*s, *p, *o]) {
                    return Ok(None);
                }
            }
            for b in &rule.builtins {
                if !slots(&b.args) {
                    return Ok(None);
                }
            }
            for b in &rule.builtins {
                b.kind.hash(&mut hash);
            }
            (rule.atoms.len(), rule.head.len(), rule.builtins.len()).hash(&mut hash);
        }
        for (i, t) in g.facts().enumerate() {
            if i.is_multiple_of(256) {
                (self.stop)()?;
            }
            if !t.into_iter().all(|id| term(id, &mut hash)) {
                return Ok(None);
            }
        }
        let key = tables::Key {
            view: view.clone(),
            digest: self.shared.digest,
            demand: "fixed-point".into(),
            seeds: (g.derived_len(), hash.finish()),
        };
        let rules = if self.compact {
            self.compiled.rules()
        } else {
            &self.program.as_ref().unwrap().stages[0].rules
        };
        if self
            .graph
            .as_mut()
            .unwrap()
            .enable_records(rules.iter())
            .is_err()
        {
            return Ok(None);
        }
        Ok(Some(key))
    }

    pub(super) fn save_stage(&self, key: tables::Key) -> Result<()> {
        let g = self.graph.as_ref().unwrap();
        let Some(records) = g.tier().records.as_ref() else {
            return Ok(());
        };
        let n = g.derived_len();
        let bytes = n.saturating_mul(size_of::<Triple>());
        if g.dead_rows() != 0
            || bytes.saturating_add(records.bytes()) as u64 > tables::capacity() / 2
        {
            return Ok(());
        }
        let Ok(mut held) = Held::try_new(&self.budget, bytes) else {
            return Ok(());
        };
        let mut rows = Vec::with_capacity(n);
        for (i, t) in g.facts().enumerate() {
            if i.is_multiple_of(256) {
                (self.stop)()?;
            }
            rows.push(t);
        }
        let records =
            match records.copy_rows_checked(0..n, n, &mut held, || -> anyhow::Result<()> {
                (self.stop)()?;
                Ok(())
            }) {
                Ok(records) => records,
                Err(e) if BudgetFailure::from_anyhow(&e).is_some() => return Ok(()),
                Err(e) => return Err(session_compile_error(e, "saving demand proofs")),
            };
        (self.stop)()?;
        self.publish(
            key,
            Arc::new(Table {
                lease: Default::default(),
                chunks: vec![Arc::new(rows)],
                keys: Vec::new(),
                overlay: None,
                exact_count: None,
                records: Some(Box::new(records)),
            }),
        );
        Ok(())
    }

    /// Cold evaluation does not need the optional proof columns. Release their
    /// charge when the budget refuses a restore, so that it has the room.
    fn discard_proofs(&mut self) {
        self.graph.as_mut().expect("prepared").discard_records();
    }

    pub(super) fn restore_stage(&mut self, key: &tables::Key) -> Result<bool> {
        let previous = self.previous.take();
        let (table, old) = if let Some(t) = tables::get(key) {
            (t, None)
        } else if let Some(old) = previous {
            let mut prior = key.clone();
            prior.view.clone_from(&old.view);
            let Some(t) = tables::get(&prior) else {
                return Ok(false);
            };
            (t, Some(old))
        } else {
            return Ok(false);
        };
        let Some(records) = table.records.as_ref() else {
            return Ok(false);
        };
        let rows = &table.chunks[0];
        let prefix = key.seeds.0;
        let g = self.graph.as_ref().unwrap();
        if rows.len() < prefix {
            return Ok(false);
        }
        for (i, t) in g.facts().enumerate() {
            if i.is_multiple_of(256) {
                (self.stop)()?;
            }
            if t != rows[i] {
                return Ok(false);
            }
        }
        let mut changes = Vec::new();
        #[cfg(test)]
        let budget = self.changes_budget.as_ref().unwrap_or(&self.budget);
        #[cfg(not(test))]
        let budget = &self.budget;
        let mut held = Held::new(budget);
        if let Some(old) = &old {
            let mut visited = 0usize;
            let mut refused = false;
            let whole = self.snap.delta.changes_since(&old.delta, |q| {
                visited += 1;
                if visited > crate::reuse::MAX_CHANGES
                    || (visited.is_multiple_of(256) && (self.stop)().is_err())
                {
                    return false;
                }
                if self.graphs.contains(&q[3]) {
                    refused =
                        push_charged(&mut changes, [q[0].0, q[1].0, q[2].0], &mut held).is_err();
                }
                !refused
            });
            (self.stop)()?;
            if refused {
                self.discard_proofs();
                return Ok(false);
            }
            if !whole {
                return Ok(false);
            }
        }
        sparkles_budget::sort_checked(&mut changes, || (self.stop)())?;
        changes.dedup();
        let mut inserted = Vec::new();
        let mut removed = Vec::new();
        if let Some(old) = old {
            let mut before = (*self.snap).clone();
            before.delta = old.delta.clone();
            for t in changes {
                (self.stop)()?;
                let contains = |snap: &Snapshot| -> Result<bool> {
                    for &graph in &self.graphs {
                        if snap.contains(&[Id(t[0]), Id(t[1]), Id(t[2]), graph])? {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                };
                let target = match (contains(&before)?, contains(&self.snap)?) {
                    (true, false) => &mut removed,
                    (false, true) => &mut inserted,
                    _ => continue,
                };
                if push_charged(target, t, &mut held).is_err() {
                    self.discard_proofs();
                    return Ok(false);
                }
            }
        }
        // Build a private candidate. A visit bound or a cache miss leaves
        // this session's pristine graph available for normal evaluation.
        let flag = Arc::new(AtomicBool::new(false));
        let limits = engine::Limits {
            max_iterations: self.shared.max_iterations,
            max_inferred: self.shared.max_derived,
            cancel: Some(flag.clone()),
            deadline: None,
            progress: None,
            budget: self.budget.clone(),
            closures: false,
            magic: None,
            sampled_planning: false,
            relations: engine::RelationRows::Counted,
            chase_mode: crate::ChaseMode::Restricted,
        };
        let stop = self.stop.clone();
        let (result, stopped) = watched(&stop, &flag, || -> anyhow::Result<_> {
            let terms = self.terms.try_copy_for_update(
                &self.budget,
                &crate::ReasonOptions {
                    cancel: Some(flag.clone()),
                    ..Default::default()
                },
            )?;
            let mut candidate = g.try_like(rows.len(), &self.budget, true)?;
            candidate.set_hidden(Arc::new(self.hidden.clone()));
            let rules = if self.compact {
                self.compiled.rules()
            } else {
                &self.program.as_ref().unwrap().stages[0].rules
            };
            candidate.enable_records(rules.iter())?;
            for chunk in rows.chunks(1024) {
                stop()?;
                candidate.try_add_batch(chunk.iter().copied())?;
            }
            let mut closure = Closure::new(candidate, terms)?;
            for i in 0..rows.len() {
                if i.is_multiple_of(256) {
                    stop()?;
                }
                let row = closure.graph.offset() + i as u32;
                if i < prefix {
                    closure.set_flag_with(row, true, true)?;
                } else if let Some((ri, vals)) = records.instance(i) {
                    closure.graph.record_instance(row, ri, vals)?;
                }
            }
            if !(inserted.is_empty() && removed.is_empty()) {
                crate::incremental::update(
                    &mut closure,
                    rules,
                    &limits,
                    &inserted,
                    &removed,
                    None,
                )?;
            }
            // try_add_batch can leave a graph unusable on refusal. Build
            // the final dense rows and proofs privately too, preserving the
            // seed graph for a cold run until the last allocation succeeds.
            let from = closure.graph.offset() + prefix as u32;
            let mut count = g.facts_since(g.offset());
            let mut result = g.try_like(closure.graph.live(), &self.budget, true)?;
            result.set_hidden(Arc::new(self.hidden.clone()));
            result.enable_records(rules.iter())?;
            for chunk in rows[..prefix].chunks(1024) {
                stop()?;
                result.try_add_batch(chunk.iter().copied())?;
            }
            let proofs = closure.graph.tier().records.as_ref().unwrap();
            for start in (from..closure.graph.len()).step_by(1024) {
                stop()?;
                let end = start.saturating_add(1024).min(closure.graph.len());
                let live = (start..end).filter(|&r| closure.graph.alive(r) && !closure.flagged(r));
                let dst = result.len();
                result.try_add_batch(live.clone().map(|r| closure.graph.triple(r)))?;
                for (dst, r) in (dst..).zip(live) {
                    count += usize::from(!self.hidden.contains(&closure.graph.triple(r)[1]));
                    if count > self.shared.max_derived {
                        return Ok(None);
                    }
                    if let Some((ri, vals)) = proofs.instance((r - closure.graph.offset()) as usize)
                    {
                        result.record_instance(dst, ri, vals)?;
                    }
                }
            }
            Ok(Some(result))
        });
        if let Some(e) = stopped {
            return Err(e);
        }
        (self.stop)()?;
        match result {
            Ok(Some(graph)) => self.graph = Some(graph),
            Ok(None) => return Ok(false),
            Err(e) if BudgetFailure::from_anyhow(&e).is_some() => {
                self.discard_proofs();
                return Ok(false);
            }
            Err(e) if e.is::<crate::incremental::Fallback>() || e.is::<InferredLimitExceeded>() => {
                return Ok(false);
            }
            Err(e) => return Err(session_compile_error(e, "demand table maintenance")),
        }
        if self.compact {
            self.compact_done = true;
            self.compact_round_overflow = true;
        }
        #[cfg(test)]
        {
            self.advanced = !inserted.is_empty() || !removed.is_empty();
        }
        Ok(true)
    }
}
