//! Reading a view's rows (spec F13 §2.2), eagerly or as an immutable shared version
//! for streaming cursors (item 1121).

use super::cell::fold_positions;
use super::*;
use sparkles_budget::sizes::{table_bytes, table_grown};
use sparkles_core::sparql::viewsvc::OrderedRewind;

/// Step duration while waiting for a view to catch up or build so cooperative
/// cancellation checks run promptly without busy-spinning.
pub(super) const WAIT_STEP: Duration = Duration::from_millis(20);

/// Fold history diff slices outside the circuit lock while admitting every allocation
/// through `admit` and polling `check`.
fn build_rewound(
    version: Arc<ViewVersion>,
    commit: u64,
    parts: Vec<HistRows>,
    check: &dyn Fn() -> Result<()>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<RewoundView> {
    type NetEntry = (Vec<Option<Term>>, (i64, usize));
    let entry_size = std::mem::size_of::<NetEntry>();
    let mut net_map: FxHashMap<Vec<Option<Term>>, (i64, usize)> = FxHashMap::default();
    let mut entries_bytes = 0u64;
    let mut seq = 0usize;
    let mut seen = 0usize;
    let parts_bytes = (parts.capacity() * std::mem::size_of::<HistRows>()) as u64;
    for part in &parts {
        for (r, w) in part.rows.iter() {
            seen += 1;
            if seen.is_multiple_of(256) {
                check()?;
            }
            if *w == 0 {
                continue;
            }
            if let Some((cur, _)) = net_map.get_mut(r) {
                *cur = cur.checked_add(*w).ok_or_else(history_weight_overflow)?;
                continue;
            }
            check()?;
            let row_b = row_retained_bytes(r);
            let old_cap = net_map.capacity();
            let new_cap = table_grown(old_cap, net_map.len(), 1);
            let old_table = table_bytes(old_cap, entry_size) as u64;
            let new_table = table_bytes(new_cap, entry_size) as u64;
            let table_peak = if new_cap != old_cap {
                old_table.saturating_add(new_table)
            } else {
                old_table
            };
            admit(
                entries_bytes
                    .saturating_add(row_b)
                    .saturating_add(table_peak)
                    .saturating_add(parts_bytes),
            )?;
            net_map.insert(r.clone(), (*w, seq));
            entries_bytes = entries_bytes.saturating_add(row_b);
            seq += 1;
        }
    }
    drop(parts);
    check()?;
    let mut n_added = 0usize;
    let mut n_removed = 0usize;
    for (i, &(w, _)) in net_map.values().enumerate() {
        if i.is_multiple_of(256) {
            check()?;
        }
        if w > 0 {
            n_added += 1;
        } else if w < 0 {
            n_removed += 1;
        }
    }
    let old_table = table_bytes(net_map.capacity(), entry_size) as u64;
    let added_cap = if n_added == 0 {
        0
    } else {
        table_grown(0, 0, n_added)
    };
    let added_table =
        table_bytes(added_cap, std::mem::size_of::<(Vec<Option<Term>>, i64)>()) as u64;
    let removed_indexed_bytes =
        (n_removed * std::mem::size_of::<(usize, Vec<Option<Term>>, i64)>()) as u64;
    let removed_final_bytes = (n_removed * std::mem::size_of::<(Vec<Option<Term>>, i64)>()) as u64;
    // Admit the peak during the split (old map table + new containers, while row payloads
    // move out without cloning).
    admit(
        entries_bytes
            .saturating_add(old_table)
            .saturating_add(added_table)
            .saturating_add(removed_indexed_bytes)
            .saturating_add(removed_final_bytes),
    )?;
    let mut added: FxHashMap<Vec<Option<Term>>, i64> = FxHashMap::default();
    if n_added > 0 {
        added.reserve(n_added);
    }
    let mut removed_indexed: Vec<(usize, Vec<Option<Term>>, i64)> = Vec::with_capacity(n_removed);
    for (i, (row, (w, idx))) in net_map.into_iter().enumerate() {
        if i.is_multiple_of(256) {
            check()?;
        }
        if w > 0 {
            added.insert(row, w);
        } else if w < 0 {
            removed_indexed.push((
                idx,
                row,
                w.checked_neg().ok_or_else(history_weight_overflow)?,
            ));
        }
    }
    removed_indexed.sort_unstable_by_key(|(idx, _, _)| *idx);
    let mut removed: Vec<(Vec<Option<Term>>, i64)> = Vec::with_capacity(removed_indexed.len());
    for (i, (_, row, w)) in removed_indexed.into_iter().enumerate() {
        if i.is_multiple_of(256) {
            check()?;
        }
        removed.push((row, w));
    }
    let rewound = RewoundView {
        version,
        commit,
        added,
        removed,
        order: None,
    };
    admit(rewound.retained_bytes())?;
    Ok(rewound)
}

/// The positions of an ordered view's rows at an earlier commit, from the positioned
/// diffs since, folded outside the circuit lock into one diff with every allocation
/// admitted.
fn build_ordered_rewind(
    version: Arc<ViewVersion>,
    commit: u64,
    parts: Vec<HistRows>,
    check: &dyn Fn() -> Result<()>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<RewoundView> {
    let parts_bytes = (parts.capacity() * std::mem::size_of::<HistRows>()) as u64;
    // the fold borrows the history's rows, so only the runs and the restored rows are new
    let (since, runs) = fold_positions(&parts, check, &mut |bytes| {
        admit(parts_bytes.saturating_add(bytes))
    })?;
    let restored: u64 = since
        .removed
        .iter()
        .map(|r| row_retained_bytes(r.row) + std::mem::size_of::<(u64, u64, WeightedRow)>() as u64)
        .sum();
    let dropped = (since.added.len() * std::mem::size_of::<(u64, u64)>()) as u64;
    admit(
        parts_bytes
            .saturating_add(runs)
            .saturating_add(restored)
            .saturating_add(dropped),
    )?;
    let order = OrderedRewind {
        dropped: since.added.iter().map(|r| (r.pos, r.count)).collect(),
        restored: since
            .removed
            .iter()
            .map(|r| (r.pos, r.count, r.row.clone()))
            .collect(),
    };
    drop(since);
    drop(parts);
    let rewound = RewoundView {
        order: Some(order),
        ..RewoundView::unchanged(version, commit)
    };
    admit(rewound.retained_bytes())?;
    Ok(rewound)
}

pub(super) fn columns_bytes(columns: &[String]) -> u64 {
    (std::mem::size_of_val(columns) + columns.iter().map(String::len).sum::<usize>()) as u64
}

type WeightedRow = (Vec<Option<Term>>, i64);

/// Decoded rows with the scratch credit that covers them. The rows are declared
/// first so that they are freed before the credit returns.
pub(super) struct ChargedRows {
    pub(super) rows: Vec<WeightedRow>,
    pub(super) lease: crate::budget::ScratchLease,
}

enum ReadSource {
    Snapshot(ViewChunks),
    Decoded(ViewRows),
}

fn history_weight_overflow() -> Error {
    crate::error("view-failed", "view history multiplicity overflows")
}

impl Runtime {
    /// The rows of view `name` (spec F13 §2.2).
    pub fn read(&self, r: &ViewRead<'_>) -> Result<ViewRows> {
        self.read_with_check(r, &|| Ok(()))
    }

    /// Like [`read`](Self::read), polling `check` cooperatively while waiting for the
    /// view, rewinding history or evaluating a fallback.
    pub fn read_with_check(
        &self,
        r: &ViewRead<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ViewRows> {
        self.read_controlled(r, check, &sparkles_core::task::Cancellation::default)
    }

    /// Read with the query's cancellation flags for nested SPARQL in a fallback circuit.
    #[doc(hidden)]
    pub fn read_controlled(
        &self,
        r: &ViewRead<'_>,
        check: &dyn Fn() -> Result<()>,
        cancellation: &dyn Fn() -> sparkles_core::task::Cancellation,
    ) -> Result<ViewRows> {
        self.read_tracked(r, check, cancellation, None)
    }

    /// Report snapshot evaluation to the request that owns this read.
    #[doc(hidden)]
    pub fn read_tracked(
        &self,
        r: &ViewRead<'_>,
        check: &dyn Fn() -> Result<()>,
        cancellation: &dyn Fn() -> sparkles_core::task::Cancellation,
        evaluated: Option<&AtomicBool>,
    ) -> Result<ViewRows> {
        match self.read_source(r, check, cancellation, None, evaluated)? {
            ReadSource::Decoded(rows) => Ok(rows),
            ReadSource::Snapshot(mut chunks) => chunks.decode(&|| {
                if r.deadline.is_some_and(|d| Instant::now() >= d) {
                    return Err(Error::Timeout);
                }
                check()
            }),
        }
    }

    /// Open a stable, lazy view read. A zero chunk size is invalid.
    pub fn read_chunks(&self, r: &ViewRead<'_>, chunk_rows: usize) -> Result<ViewChunks> {
        if chunk_rows == 0 {
            return Err(Error::invalid("a view chunk must hold at least one row"));
        }
        match self.read_source(
            r,
            &|| Ok(()),
            &sparkles_core::task::Cancellation::default,
            Some(chunk_rows),
            None,
        )? {
            ReadSource::Snapshot(chunks) => Ok(chunks),
            ReadSource::Decoded(_) => Err(crate::error("view-failed", "expected a view snapshot")),
        }
    }

    fn read_source(
        &self,
        r: &ViewRead<'_>,
        check: &dyn Fn() -> Result<()>,
        cancellation: &dyn Fn() -> sparkles_core::task::Cancellation,
        chunk_rows: Option<usize>,
        evaluated: Option<&AtomicBool>,
    ) -> Result<ReadSource> {
        let open = ViewOpen {
            read: ViewRead {
                name: r.name,
                at: r.at,
                snap: r.snap,
                allow_stale: r.allow_stale,
                caller: r.caller,
                deadline: r.deadline,
                aggregate_errors: r.aggregate_errors,
                memory_parent: r.memory_parent,
                memory_pool: r.memory_pool,
                max_memory_bytes: r.max_memory_bytes,
            },
        };
        let control = Control {
            deadline: r.deadline,
            ..Control::none()
        };
        let combined = || {
            control.check()?;
            check()
        };
        // The memory of the read is set up once the view admits the caller, so that a
        // refusal comes before any memory parent is resolved or reserved.
        let mut memory = None;
        let opened = self.open_view(&open, &combined, &mut |bytes| {
            let (_, _, _, scratch) = self.fallback_memory(r, &mut memory)?;
            scratch.try_reserve(bytes.saturating_sub(scratch.bytes()))
        })?;
        self.fallback_memory(r, &mut memory)?;
        let (pool, parent, budget, mut scratch) = memory.expect("set up above");
        let snapshot = match opened {
            OpenedView::Shared(version) | OpenedView::Owned(version) => {
                let commit = version.commit;
                RewoundView::unchanged(version, commit)
            }
            OpenedView::Rows(rows) => return Ok(ReadSource::Decoded(rows)),
            OpenedView::Rewound(rewound) => rewound,
            OpenedView::Rebuild(rebuild) => {
                if let Some(evaluated) = evaluated {
                    evaluated.store(true, Ordering::Release);
                }
                let cancellation = cancellation();
                let check_fallback = || {
                    cancellation.check()?;
                    combined()
                };
                check_fallback()?;
                let whole = key::whole_reason_on(rebuild.access.as_ref(), &rebuild.snap)
                    .map(str::to_string)
                    .or_else(|| rebuild.inference.as_ref().map(|i| i.reason().to_string()));
                let mut c = Circuit::new(
                    compile(&rebuild.query, whole.as_deref())?,
                    rebuild.access.clone(),
                );
                c.inference = rebuild.inference.clone();
                c.aggregate_errors = Some(rebuild.aggregate_errors);
                c.set_runtime_pool(pool.clone(), parent);
                let limit = match (rebuild.max_memory_bytes, r.max_memory_bytes) {
                    (Some(view), Some(request)) => Some(view.min(request)),
                    (view, request) => view.or(request),
                };
                c.set_local_limit(limit);
                let control = Control {
                    deadline: rebuild.deadline,
                    ..Control::none()
                };
                let snap = sparkles_core::sparql::with_union_default(
                    rebuild.snap,
                    &sparkles_core::sparql::QueryOptions {
                        union_default_graph: Some(rebuild.union_default_graph),
                        ..Default::default()
                    },
                );
                #[cfg(test)]
                fire_fallback_hook(FallbackEvent::Evaluating(c.local_limit()));
                c.build_for_read(
                    snap,
                    &control,
                    crate::pass::BuildChecks {
                        check: &check_fallback,
                        cancellation: &cancellation,
                    },
                )?;
                #[cfg(test)]
                fire_fallback_hook(FallbackEvent::Built);
                if chunk_rows.is_some() {
                    // A transient circuit has no published version. Freeze its id
                    // pages with their own credit, then release the operators.
                    c.set_version_pool(Some(Arc::new(AtomicU64::new(0))))?;
                    let mut version = c.version.take().expect("table was published");
                    Arc::make_mut(&mut version).evaluated_under = rebuild.evaluated_under;
                    // The temporary circuit goes away, but its frozen pages
                    // and every outstanding chunk still share its local cap.
                    budget.set_local_limit(limit);
                    budget.set_publication_local(version.retained_bytes());
                    check_fallback()?;
                    RewoundView::unchanged(version, rebuild.commit)
                } else {
                    // The decoded rows stay with the scratch credit that covers them in an
                    // owner that frees the rows first, and the detached credit goes straight
                    // into the returned rows, so no error return releases the credit while
                    // the rows are still allocated.
                    let mut charged = c
                        .rows_charged_checked(&check_fallback)
                        .map(|(rows, lease)| ChargedRows { rows, lease })?;
                    #[cfg(test)]
                    fire_fallback_hook(FallbackEvent::Decoded(&charged.rows));
                    charged.lease.try_reserve(columns_bytes(&rebuild.columns))?;
                    let mut out = ViewRows {
                        columns: rebuild.columns.to_vec(),
                        rows: charged.rows,
                        commit: rebuild.commit,
                        evaluated_under: rebuild.evaluated_under,
                        lease: None,
                    };
                    out.lease = c.detach_scratch_lease(&mut charged.lease);
                    check_fallback()?;
                    return Ok(ReadSource::Decoded(out));
                }
            }
        };
        scratch.try_set(snapshot.retained_bytes())?;
        // Splitting a chunk out of the decoder transfers its parent credit.
        // Make the read itself that parent so all retained chunks and the
        // rewind remain charged together, even without a query pool.
        let budget = if chunk_rows.is_some() {
            let (parent, _) = budget.handle().preparation_parent(pool.as_ref())?;
            crate::budget::ViewBudget::new(None, Some(parent))
        } else {
            budget
        };
        Ok(ReadSource::Snapshot(ViewChunks::new(
            snapshot,
            scratch,
            budget,
            chunk_rows.unwrap_or(usize::MAX),
            r.deadline,
        )))
    }

    /// Open view `open.read.name` for streaming reads without holding the circuit lock
    /// across pulls or copying its rows on current and stale reads (item 1121).
    pub fn open_view(
        &self,
        open: &ViewOpen<'_>,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<OpenedView> {
        self.open_with_support(open, check, admit, None)
    }

    fn open_with_support(
        &self,
        open: &ViewOpen<'_>,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
        support: Option<Option<&oxrdf::Triple>>,
    ) -> Result<OpenedView> {
        let _operation = Operation::enter();
        let r = &open.read;
        let wait = Instant::now() + self.opts.read().view_wait;
        let until = r.deadline.map_or(wait, |d| d.min(wait));
        let mut final_check = false;
        // a read is audited once for each (decision, generation) pair so that a
        // view replacement with equal grants across a wait emits a fresh record
        let mut last: Option<(ViewDecision, u64)> = None;
        loop {
            let round_start = self.round_epoch();
            check()?;
            if self.is_closed() {
                return Err(crate::error("views-unavailable", "the dataset is closing"));
            }
            if r.deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(Error::Timeout);
            }
            let now = Instant::now();
            let reg_guard = if final_check || now >= until {
                self.reg.try_lock()
            } else {
                self.reg.try_lock_until((now + WAIT_STEP).min(until))
            };
            let entry = if let Some(reg) = reg_guard {
                check()?;
                if r.deadline.is_some_and(|d| Instant::now() >= d) {
                    return Err(Error::Timeout);
                }
                if self.is_closed() {
                    return Err(crate::error("views-unavailable", "the dataset is closing"));
                }
                let e = reg.view(r.name)?;
                let info = e
                    .cell
                    .as_ref()
                    .filter(|_| {
                        r.caller
                            .is_some_and(|c| c.binds_guards() && support::patterned(c))
                    })
                    .and_then(|cell| cell.info.try_lock());
                // A snapshot proof must not authorize a historical rewind or
                // a rebuild under different aggregate semantics.
                let (grants, generation) = self.view_grants(
                    e,
                    info.as_deref().filter(|i| {
                        (r.at == i.applied || r.allow_stale)
                            && r.aggregate_errors.is_none_or(|m| m == reg.aggregate_errors)
                    }),
                );
                drop(info);
                Some((
                    e.cell.clone(),
                    grants,
                    generation,
                    e.suspended.clone(),
                    e.error.clone(),
                    reg.aggregate_errors,
                    reg.mode_gen,
                    reg.host_seq,
                ))
            } else {
                None
            };
            if let Some((cell, grants, generation, suspended, error, errors, mode_gen, host_seq)) =
                entry
            {
                // Decided on the entry just read, before its state is reported and
                // before any wait, evaluation or allocation for the read. After a wait, decide again on the
                // attachment whose rows this iteration may return.
                let decided = if support.is_some() {
                    self.decide_support(r.caller, &grants, r.deadline, check)
                } else {
                    self.decide_cached(r.name, r.caller, &grants, generation, r.deadline, check)
                };
                let proof = grants
                    .publication()
                    .filter(|_| decided.0 == ViewDecision::Allow(ViewAllow::Contained));
                if last != Some((decided.0, generation)) {
                    self.audit(r.name, r.caller, ViewOp::Read, decided);
                }
                last = Some((decided.0, generation));
                if !decided.0.allowed() {
                    return Err(super::auth::refused(r.name));
                }
                let details_visible = || {
                    grants.details_visible(r.caller, &|| {
                        r.deadline.is_none_or(|d| Instant::now() < d) && check().is_ok()
                    })
                };
                if let Some(why) = suspended {
                    let why = if details_visible() {
                        &why
                    } else {
                        "rebuild required"
                    };
                    return Err(crate::error(
                        "view-suspended",
                        format!("the view {:?} is suspended ({why}); rebuild it", r.name),
                    ));
                }
                if let Some(err) = error {
                    let err = if details_visible() {
                        &err
                    } else {
                        "attachment failed"
                    };
                    return Err(crate::error(
                        "view-failed",
                        format!("the view {:?} failed: {err}", r.name),
                    ));
                }
                if let Some(cell) = cell {
                    // The mode generation, reading and status are checked against the
                    // current runtime mode generation under the state lock so a delayed
                    // reader never accepts an old-generation version published after a
                    // newer mode was recorded.
                    'observe: {
                        if !self.mode_is_current(mode_gen, host_seq)
                            || cell.info.try_lock().is_none_or(|i| i.mode_gen != mode_gen)
                        {
                            break 'observe;
                        }
                        #[cfg(test)]
                        if let Some(hook) = self.before_read_state_hook.lock().clone() {
                            hook();
                        }
                        #[cfg(test)]
                        fire_open_view_state_hook();
                        let now = Instant::now();
                        let st_guard = if final_check || now >= until {
                            cell.state.try_lock()
                        } else {
                            cell.state.try_lock_until((now + WAIT_STEP).min(until))
                        };
                        let Some(st) = st_guard else {
                            break 'observe;
                        };
                        check()?;
                        if self.is_closed() {
                            return Err(crate::error(
                                "views-unavailable",
                                "the dataset is closing",
                            ));
                        }
                        if r.deadline.is_some_and(|d| Instant::now() >= d) {
                            return Err(Error::Timeout);
                        }
                        if !self.mode_is_current(mode_gen, host_seq) || st.mode_gen != mode_gen {
                            break 'observe;
                        }
                        if let Some(proof) = proof
                            && st
                                .circuit
                                .version
                                .as_ref()
                                .is_none_or(|v| !proof.version.ptr_eq(&Arc::downgrade(v)))
                        {
                            break 'observe;
                        }
                        let held = st.circuit.aggregate_errors.unwrap_or(errors);
                        // another reading of errors than the view's: evaluate the
                        // view's query at the reader's snapshot without touching
                        // the view's state
                        if let Some(m) = r.aggregate_errors.filter(|m| *m != held) {
                            if support.is_some() {
                                return Err(crate::error(
                                    "unsupported-option",
                                    "support requires the view’s aggregate error mode",
                                ));
                            }
                            return self.open_evaluate_under(st, open, m, admit);
                        }
                        let Some(status) = cell.info.try_lock().map(|i| i.status.clone()) else {
                            break 'observe;
                        };
                        check()?;
                        if r.deadline.is_some_and(|d| Instant::now() >= d) {
                            return Err(Error::Timeout);
                        }
                        if !self.mode_is_current(mode_gen, host_seq) {
                            break 'observe;
                        }
                        match status {
                            Status::Failed { code, message } => {
                                let code = if code == "view-failed" {
                                    "view-failed"
                                } else {
                                    "view-suspended"
                                };
                                return Err(crate::error(
                                    code,
                                    format!("the view {:?}: {message}", r.name),
                                ));
                            }
                            Status::Ready => {
                                let restricted = st
                                    .circuit
                                    .access
                                    .as_ref()
                                    .is_some_and(|a| !a.reads_everything());
                                let ev_mismatch = if restricted {
                                    r.snap.or(st.circuit.snap.as_ref()).is_some_and(|s| {
                                        let (snap_gen, snap_ev) = s.evidence_visibility_stamp();
                                        snap_ev.as_deref() != st.circuit.evidence_key()
                                            || snap_ev.as_deref() == Some("unavailable")
                                            || (!sparkles_core::view_contract::bridge::snapshot_has_pinned_evidence(s)
                                                && snap_gen != st.circuit.managed_generation())
                                    })
                                } else {
                                    false
                                };
                                if let Some(triple) = support {
                                    if ev_mismatch {
                                        return Err(super::auth::refused(r.name));
                                    }
                                    if st.circuit.applied == r.at || r.allow_stale {
                                        let control = Control {
                                            deadline: r.deadline,
                                            ..Control::none()
                                        };
                                        return st
                                            .circuit
                                            .support_rows(triple, &control, check, admit)
                                            .map(OpenedView::Rows);
                                    }
                                    if st.circuit.applied > r.at {
                                        return Err(crate::error(
                                            "view-ahead",
                                            "the view does not retain historical witnesses",
                                        ));
                                    }
                                }
                                if ev_mismatch && proof.is_some() {
                                    break 'observe;
                                }
                                if ev_mismatch {
                                    // A pinned historical snapshot with a distinct evidence
                                    // configuration evaluates directly rather than waiting
                                    // for live head to change; otherwise let a runtime
                                    // round refresh or fail closed on live head.
                                    if let Some(snap) = r.snap
                                        && sparkles_core::view_contract::bridge::snapshot_has_pinned_evidence(snap)
                                    {
                                        return self
                                            .prepare_rebuild(&st, open, snap, held, None, admit);
                                    }
                                } else if st.circuit.applied == r.at || r.allow_stale {
                                    let version = st.circuit.version.clone().ok_or_else(|| {
                                        crate::error(
                                            "view-failed",
                                            format!(
                                                "the view {:?} has no materialized result",
                                                r.name
                                            ),
                                        )
                                    })?;
                                    drop(st);
                                    return Ok(OpenedView::Shared(version));
                                } else if st.circuit.applied > r.at {
                                    return self.open_read_back(st, open, held, check, admit);
                                }
                            }
                            Status::Building => {}
                        }
                    }
                }
            }
            check()?;
            if self.is_closed() {
                return Err(crate::error("views-unavailable", "the dataset is closing"));
            }
            if r.deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(Error::Timeout);
            }
            if final_check || Instant::now() >= until {
                return Err(crate::error(
                    "view-behind",
                    format!(
                        "the view {:?} has not reached commit {} yet; retry, or read it with view:allowStale true",
                        r.name, r.at
                    ),
                ));
            }
            self.kick();
            let step = (Instant::now() + WAIT_STEP).min(until);
            #[cfg(test)]
            self.before_observer_wait(until);
            self.wait_round_after(round_start, step);
            check()?;
            if r.deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(Error::Timeout);
            }
            final_check = Instant::now() >= until;
        }
    }

    /// Open a view at `r.at` when its circuit has moved past it: rewind from history
    /// outside the circuit lock, or prepare a snapshot evaluation when history expired.
    fn open_read_back(
        &self,
        st: parking_lot::MutexGuard<'_, Slot>,
        open: &ViewOpen<'_>,
        held: sparkles_core::sparql::AggregateErrors,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<OpenedView> {
        let r = &open.read;
        let restricted = st
            .circuit
            .access
            .as_ref()
            .is_some_and(|a| !a.reads_everything());
        let ev_active = restricted
            && (st.circuit.evidence_key().is_some()
                || r.snap
                    .or(st.circuit.snap.as_ref())
                    .is_some_and(|s| s.has_evidence_projection_or_unavailable()));
        let beyond_retention = st.view_limits.get(r.name).is_some_and(|&(_, keep)| {
            keep != 0 && st.circuit.applied.saturating_sub(r.at) > keep as u64
        });
        let ordered = st.circuit.ordered();
        let parts = if ev_active || beyond_retention {
            None
        } else {
            st.history_rows_since(r.at, check, admit)?
        };
        if let Some(parts) = parts {
            let version = st.circuit.version.clone().ok_or_else(|| {
                crate::error(
                    "view-failed",
                    format!("the view {:?} has no materialized result", r.name),
                )
            })?;
            drop(st);
            if parts.is_empty() {
                return Ok(OpenedView::Rewound(RewoundView::unchanged(version, r.at)));
            }
            let rewound = if ordered {
                build_ordered_rewind(version, r.at, parts, check, admit)?
            } else {
                build_rewound(version, r.at, parts, check, admit)?
            };
            return Ok(OpenedView::Rewound(rewound));
        }
        let ahead = || {
            crate::error(
                "view-ahead",
                format!(
                    "the view {:?} has moved past commit {} and cannot read it again; retry, or read it with view:allowStale true",
                    r.name, r.at
                ),
            )
        };
        let Some(snap) = r.snap.filter(|s| s.commit == r.at) else {
            return Err(ahead());
        };
        self.prepare_rebuild(&st, open, snap, held, None, admit)
    }

    /// The fallback pool and memory parent of read `r`, its view budget and its scratch
    /// lease, set up in `memory` on first use.
    #[allow(clippy::type_complexity)]
    fn fallback_memory<'m>(
        &self,
        r: &ViewRead<'_>,
        memory: &'m mut Option<(
            Option<Arc<QueryPool>>,
            Option<ParentHandle>,
            crate::budget::ViewBudget,
            crate::budget::ScratchLease,
        )>,
    ) -> Result<(
        &'m mut Option<Arc<QueryPool>>,
        &'m mut Option<ParentHandle>,
        &'m mut crate::budget::ViewBudget,
        &'m mut crate::budget::ScratchLease,
    )> {
        if memory.is_none() {
            let (pool, parent) = self.resolve_fallback_budget(r)?;
            let budget = crate::budget::ViewBudget::new(r.max_memory_bytes, parent.clone());
            let scratch = budget.scratch_lease();
            *memory = Some((pool, parent, budget, scratch));
        }
        let (pool, parent, budget, scratch) = memory.as_mut().expect("set up above");
        Ok((pool, parent, budget, scratch))
    }

    /// Resolve a coherent `(pool, parent)` pair for fallback evaluation (`read_back` /
    /// `evaluate_under`) so `parent.domain()` always matches `pool`, unpooled callers
    /// never bypass `self.pool`, and `Ctx::memory_parent()` is invoked lazily.
    fn resolve_fallback_budget(
        &self,
        r: &ViewRead<'_>,
    ) -> Result<(Option<Arc<QueryPool>>, Option<ParentHandle>)> {
        let unpooled_id = sparkles_budget::MemoryDomain::unpooled().id();
        if let Some(rp) = r.memory_pool {
            if let Some(get_parent) = r.memory_parent {
                let parent = get_parent()?;
                if parent.domain() != rp.domain() {
                    return Err(Error::invalid(
                        "view read memory_parent domain does not match memory_pool",
                    ));
                }
                return Ok((Some(rp.clone()), Some(parent)));
            }
            return Ok((Some(rp.clone()), Some(rp.work_parent())));
        }
        if let Some(sp) = &self.pool {
            if let Some(get_parent) = r.memory_parent {
                let parent = get_parent()?;
                if parent.domain() == sp.domain() {
                    return Ok((Some(sp.clone()), Some(parent)));
                }
                if parent.domain() == unpooled_id {
                    // An unpooled query reading a pooled dataset's view must still enforce
                    // both the outer query's aggregate limit and the dataset's QueryPool
                    // during fallback evaluation.
                    return Ok((Some(sp.clone()), Some(sp.combine_unpooled_parent(parent))));
                }
                return Err(Error::invalid(
                    "view read memory_parent belongs to another QueryPool without matching memory_pool",
                ));
            }
            return Ok((Some(sp.clone()), Some(sp.work_parent())));
        }
        if let Some(get_parent) = r.memory_parent {
            let parent = get_parent()?;
            if parent.domain() != unpooled_id {
                return Err(Error::invalid(
                    "pooled view read memory_parent requires its matching memory_pool",
                ));
            }
            return Ok((None, Some(parent)));
        }
        Ok((None, None))
    }

    /// Open a view evaluated under the reader's `AggregateErrors` reading `m`, which
    /// differs from the view's. The view's state is neither read nor changed.
    fn open_evaluate_under(
        &self,
        st: parking_lot::MutexGuard<'_, Slot>,
        open: &ViewOpen<'_>,
        m: sparkles_core::sparql::AggregateErrors,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<OpenedView> {
        let r = &open.read;
        let Some(snap) = r.snap else {
            return Err(crate::error(
                "view-reading",
                format!(
                    "the view {:?} keeps another reading of aggregate errors than {m}, and there is no snapshot to evaluate its query at",
                    r.name
                ),
            ));
        };
        self.prepare_rebuild(&st, open, snap, m, Some(m), admit)
    }

    fn prepare_rebuild(
        &self,
        st: &Slot,
        open: &ViewOpen<'_>,
        snap: &Arc<sparkles_core::store::Snapshot>,
        aggregate_errors: sparkles_core::sparql::AggregateErrors,
        evaluated_under: Option<sparkles_core::sparql::AggregateErrors>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<OpenedView> {
        if st.graph.is_some() && graphs::mints(&st.query) {
            // an evaluation of its own would mint other nodes than the view's graph holds
            return Err(crate::error(
                "view-ahead",
                format!(
                    "the graph view {:?} cannot be evaluated again for commit {}; read its graph",
                    open.read.name, snap.commit
                ),
            ));
        }
        let union_default_graph = st
            .circuit
            .snap
            .as_ref()
            .map_or(snap.union_default_graph, |s| s.union_default_graph);
        let rebuild = ViewRebuild {
            columns: st.vars.clone(),
            query: st.query.clone(),
            snap: snap.clone(),
            access: st.circuit.access.clone(),
            deadline: open.read.deadline.or_else(|| self.control().deadline),
            // A subscriber can close between rounds. Resolve live consumers
            // under the slot lock before handing a rebuild to either executor.
            max_memory_bytes: st.active_limit(),
            union_default_graph,
            patterns: st.circuit.rebuild_patterns.clone(),
            template_columns: st.circuit.template_columns.clone(),
            inference: st.circuit.inference.clone(),
            aggregate_errors,
            commit: snap.commit,
            evaluated_under,
            fallback_pool: self.pool.clone(),
        };
        // The planner clones algebra and template terms from the stored query.
        // Cover that staging before handing the parsed query to the child.
        let planning_bytes = (st.query_text_bytes as u64).saturating_mul(16);
        admit(
            (std::mem::size_of::<ViewRebuild>() as u64)
                .saturating_add(rebuild.snapshot_bytes())
                .saturating_add(planning_bytes),
        )?;
        Ok(OpenedView::Rebuild(Box::new(rebuild)))
    }
}

impl Runtime {
    /// The published aggregate-error reading for an optional planning warning.
    pub fn view_reading(
        &self,
        name: &str,
        deadline: Option<Instant>,
    ) -> Option<sparkles_core::sparql::AggregateErrors> {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return None;
        }
        let reg = self.reg.try_lock()?;
        reg.view(name).ok()?;
        (reg.host_seq != 0 && reg.host_seq == self.host_seq()).then_some(reg.aggregate_errors)
    }
}

impl ViewSource for Runtime {
    fn support_rows(
        &self,
        open: &ViewOpen<'_>,
        triple: Option<&oxrdf::Triple>,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<ViewRows> {
        match self.open_with_support(open, check, admit, Some(triple))? {
            OpenedView::Rows(rows) => Ok(rows),
            _ => Err(crate::error("view-failed", "no support rows")),
        }
    }
    fn read_view(&self, r: &ViewRead<'_>) -> Result<ViewRows> {
        self.read(r)
    }
    fn read_view_with_check(
        &self,
        r: &ViewRead<'_>,
        check: &dyn Fn() -> Result<()>,
        cancellation: &dyn Fn() -> sparkles_core::task::Cancellation,
    ) -> Result<ViewRows> {
        self.read_controlled(r, check, cancellation)
    }
    fn streams_views(&self) -> bool {
        true
    }
    fn open_view(
        &self,
        open: &ViewOpen<'_>,
        check: &dyn Fn() -> Result<()>,
        admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<OpenedView> {
        Runtime::open_view(self, open, check, admit)
    }
    fn view_reading(
        &self,
        name: &str,
        deadline: Option<Instant>,
    ) -> Option<sparkles_core::sparql::AggregateErrors> {
        Runtime::view_reading(self, name, deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sparkles_core::store::StoreOptions;

    fn fixture() -> (Store, Arc<Runtime>) {
        let s = Store::in_memory(StoreOptions::default());
        let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
        rt.set_host(Arc::new(OpenHost));
        rt.put(&s, "v", ViewDef::table("SELECT ?s WHERE { ?s <urn:p> ?o }"))
            .unwrap();
        let data = (0..512)
            .map(|i| format!("<urn:s{i}> <urn:p> 1 . "))
            .collect::<String>();
        sparkles_core::sparql::update::update(
            &s,
            &format!("INSERT DATA {{ {data} }}"),
            &Default::default(),
        )
        .unwrap();
        rt.round(&s);
        (s, rt)
    }

    #[test]
    fn chunks_bound_decoding_and_pin_history_and_fallback() {
        let (s, rt) = fixture();
        let snap = s.snapshot();
        let mut read = ViewRead {
            name: "v",
            at: snap.commit,
            snap: Some(&snap),
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: Some(4096),
        };
        assert!(rt.read(&read).is_err());
        assert!(rt.read_chunks(&read, 0).is_err());
        let mut held = Vec::new();
        let mut tight = rt.read_chunks(&read, 7).unwrap();
        loop {
            match tight.next().expect("retained chunks must hit the read cap") {
                Ok(chunk) => held.push(chunk),
                Err(Error::BudgetExceeded(b)) => {
                    assert_eq!(b.limit, 4096);
                    break;
                }
                Err(e) => panic!("unexpected read error: {e}"),
            }
        }
        assert!(held.len() >= 2);
        assert!(tight.next().is_none());
        drop(held);
        let chunks = rt.read_chunks(&read, 7).unwrap();
        let check = |chunks: ViewChunks| {
            let mut seen = std::collections::BTreeSet::new();
            for page in chunks {
                let page = page.unwrap();
                assert_eq!(page.commit, snap.commit);
                assert!((1..=7).contains(&page.rows.len()));
                for (terms, w) in page.rows {
                    assert_eq!(w, 1);
                    assert!(seen.insert(terms[0].as_ref().unwrap().to_string()));
                }
            }
            assert_eq!(seen, (0..512).map(|i| format!("<urn:s{i}>")).collect());
        };
        sparkles_core::sparql::update::update(
            &s,
            "DELETE DATA { <urn:s0> <urn:p> 1 }; INSERT DATA { <urn:new> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        rt.round(&s);
        check(chunks);
        check(rt.read_chunks(&read, 7).unwrap());
        read.max_memory_bytes = None;
        read.aggregate_errors = Some(sparkles_core::sparql::AggregateErrors::Sparkles);
        check(rt.read_chunks(&read, 7).unwrap());
        read.aggregate_errors = None;
        read.max_memory_bytes = Some(1);
        read.allow_stale = true;
        let mut chunks = rt.read_chunks(&read, 1).unwrap();
        assert!(chunks.next().unwrap().is_err());
        assert!(chunks.next().is_none());
    }

    #[test]
    fn fallback_chunk_decode_inherits_the_view_limit() {
        let s = Store::in_memory(StoreOptions::default());
        let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
        rt.set_host(Arc::new(OpenHost));
        let mut def = ViewDef::table("SELECT ?o WHERE { ?s <urn:p> ?o }");
        def.memory_bytes = 64 << 10;
        rt.put(&s, "v", def).unwrap();
        sparkles_core::sparql::update::update(
            &s,
            &format!(
                r#"INSERT DATA {{ <urn:s> <urn:p> "{}" }}"#,
                "x".repeat(128 << 10)
            ),
            &Default::default(),
        )
        .unwrap();
        rt.round(&s);
        let snap = s.snapshot();
        let read = ViewRead {
            name: "v",
            at: snap.commit,
            snap: Some(&snap),
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: Some(sparkles_core::sparql::AggregateErrors::Sparkles),
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        };
        let mut chunks = rt.read_chunks(&read, 1).unwrap();
        assert!(
            matches!(chunks.next(), Some(Err(Error::BudgetExceeded(b))) if b.limit == 64 << 10)
        );
    }

    #[test]
    fn readers_check_controls_while_registry_is_busy() {
        let (s, rt) = fixture();
        let reader = rt.clone();
        let reg = rt.reg.lock();
        let (ready, entered) = std::sync::mpsc::channel();
        let (sender, result) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let snap = s.snapshot();
        let child = std::thread::spawn(move || {
            let open = ViewOpen {
                read: ViewRead {
                    name: "v",
                    at: snap.commit,
                    snap: Some(&snap),
                    allow_stale: true,
                    caller: None,
                    deadline: None,
                    aggregate_errors: None,
                    memory_parent: None,
                    memory_pool: None,
                    max_memory_bytes: None,
                },
            };
            let announced = std::cell::Cell::new(false);
            let got = reader.open_view(
                &open,
                &|| {
                    if !announced.replace(true) {
                        ready.send(()).unwrap();
                    }
                    if flag.load(Ordering::Relaxed) {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
                &mut |_| Ok(()),
            );
            sender.send(matches!(got, Err(Error::Cancelled))).unwrap();
        });
        entered.recv_timeout(Duration::from_secs(1)).unwrap();
        cancel.store(true, Ordering::Relaxed);
        let stopped = result.recv_timeout(Duration::from_secs(1));
        drop(reg);
        child.join().unwrap();
        assert!(
            stopped.unwrap(),
            "the read must stop before the registry is released"
        );
    }

    #[test]
    fn paused_versions_spend_pool_credit_until_last_reader() {
        let (s, rt) = fixture();
        let version = {
            let reg = rt.reg.lock();
            let cell = reg.views.get("v").unwrap().cell.as_ref().unwrap();
            cell.state.lock().circuit.version.clone().unwrap()
        };
        let second_reader = version.clone();
        let before = rt.published_views.load(Ordering::Relaxed);
        assert_eq!(before, version.published_bytes());
        let state = rt.get(&s, "v").unwrap().state_bytes;
        rt.set_options(RuntimeOptions {
            views_memory: Some(state + before / 2),
            ..rt.options()
        });
        sparkles_core::sparql::update::update(
            &s,
            "DELETE DATA { <urn:s0> <urn:p> 1 }",
            &Default::default(),
        )
        .unwrap();
        rt.round(&s);
        assert!(matches!(
            rt.get(&s, "v").unwrap().state,
            ViewState::Suspended { .. }
        ));
        assert_eq!(rt.published_views.load(Ordering::Relaxed), before);
        drop(version);
        assert_eq!(rt.published_views.load(Ordering::Relaxed), before);
        drop(second_reader);
        assert_eq!(rt.published_views.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn overlapping_term_tables_share_the_large_key_charge() {
        let (s, rt) = fixture();
        let update = |text: &str| {
            sparkles_core::sparql::update::update(&s, text, &Default::default()).unwrap()
        };
        update(&format!(
            "INSERT DATA {{ <urn:a> <urn:label> \"{}\" }}",
            "x".repeat(256 << 10)
        ));
        rt.put(
            &s,
            "local",
            ViewDef::table("SELECT (CONCAT(\"v-\", ?text) AS ?value) { ?s <urn:label> ?text }"),
        )
        .unwrap();
        rt.round(&s);
        let cell = rt.reg.lock().views["local"].cell.clone().unwrap();
        let get_version = || cell.state.lock().circuit.version.clone().unwrap();
        let old = get_version();
        assert_eq!(old.terms.len(), 1);
        let before = rt.published_views.load(Ordering::Relaxed);
        let local_state = rt.get(&s, "local").unwrap().state_bytes;
        let other_state = rt.get(&s, "v").unwrap().state_bytes;
        rt.set_options(RuntimeOptions {
            views_memory: Some(local_state + other_state + (64 << 10)),
            ..rt.options()
        });
        update("INSERT DATA { <urn:b> <urn:label> \"y\" }");
        rt.round(&s);
        assert!(matches!(
            rt.get(&s, "local").unwrap().state,
            ViewState::Current
        ));
        let new = get_version();
        assert_eq!(new.terms.len(), 2);
        assert!(!Arc::ptr_eq(&old.terms, &new.terms));
        assert!(rt.published_views.load(Ordering::Relaxed) - before < 64 << 10);
        rt.delete("local").unwrap();
        rt.delete("v").unwrap();
        rt.round(&s);
        drop(new);
        assert!(rt.published_views.load(Ordering::Relaxed) >= 256 << 10);
        drop(old);
        assert_eq!(rt.published_views.load(Ordering::Relaxed), 0);
        // A subscriber can keep the circuit's term backing alive after detachment.
        assert_eq!(cell.state.lock().circuit.terms.key_count(), 2);
    }

    #[test]
    fn repeated_history_keys_poll_controls_during_the_fold() {
        let (_, rt) = fixture();
        let version = {
            let reg = rt.reg.lock();
            let cell = reg.views.get("v").unwrap().cell.as_ref().unwrap();
            cell.state.lock().circuit.version.clone().unwrap()
        };
        let part = HistRows::unordered(vec![(vec![None], 1); 1600].into());
        let admitted = std::cell::Cell::new(0);
        let outcome = build_rewound(
            version,
            0,
            vec![part],
            &|| {
                let checks = admitted.get() + 1;
                admitted.set(checks);
                if checks == 5 {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            },
            &mut |_| Ok(()),
        );
        assert!(matches!(outcome, Err(Error::Cancelled)));
    }
}

#[cfg(test)]
thread_local! {
    static OPEN_VIEW_STATE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct OpenViewStateHookGuard;

#[cfg(test)]
impl Drop for OpenViewStateHookGuard {
    fn drop(&mut self) {
        OPEN_VIEW_STATE_HOOK.with(|h| *h.borrow_mut() = None);
    }
}

#[cfg(test)]
pub(crate) fn set_open_view_state_hook(f: impl FnMut() + 'static) -> OpenViewStateHookGuard {
    OPEN_VIEW_STATE_HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    OpenViewStateHookGuard
}

#[cfg(test)]
fn fire_open_view_state_hook() {
    let f = OPEN_VIEW_STATE_HOOK.with(|h| h.borrow_mut().take());
    if let Some(mut f) = f {
        f();
        OPEN_VIEW_STATE_HOOK.with(|h| {
            if h.borrow().is_none() {
                *h.borrow_mut() = Some(f);
            }
        });
    }
}

/// A point in an eager fallback rebuild that a unit test observes.
#[cfg(test)]
pub(crate) enum FallbackEvent<'a> {
    /// Evaluation is about to start, after the rebuild's staging was admitted.
    Evaluating(Option<u64>),
    /// The evaluation pass returned.
    Built,
    /// The rows were decoded under their scratch credit.
    Decoded(&'a [WeightedRow]),
}

#[cfg(test)]
type FallbackHook = Box<dyn FnMut(FallbackEvent<'_>)>;

#[cfg(test)]
thread_local! {
    static FALLBACK_HOOK: std::cell::RefCell<Option<FallbackHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct FallbackHookGuard;

#[cfg(test)]
impl Drop for FallbackHookGuard {
    fn drop(&mut self) {
        FALLBACK_HOOK.with(|h| *h.borrow_mut() = None);
    }
}

/// Observe this thread's eager fallback rebuilds until the guard drops.
#[cfg(test)]
pub(crate) fn set_fallback_hook(f: impl FnMut(FallbackEvent<'_>) + 'static) -> FallbackHookGuard {
    FALLBACK_HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    FallbackHookGuard
}

#[cfg(test)]
fn fire_fallback_hook(event: FallbackEvent<'_>) {
    let f = FALLBACK_HOOK.with(|h| h.borrow_mut().take());
    if let Some(mut f) = f {
        f(event);
        FALLBACK_HOOK.with(|h| {
            if h.borrow().is_none() {
                *h.borrow_mut() = Some(f);
            }
        });
    }
}
