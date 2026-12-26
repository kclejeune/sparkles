//! Attaching views to circuits, recovering their checkpoints, and compiling every
//! circuit again when the dataset's inference changes.

use super::*;

/// Read `path` from an already-opened file descriptor, bounding both the `ScratchLease`
/// reservation and the actual bytes read to the open file's metadata length so concurrent
/// file growth cannot allocate past the reservation.
pub(super) fn read_bounded_file(
    path: &std::path::Path,
    lease: &mut super::super::budget::ScratchLease,
) -> std::result::Result<Option<Vec<u8>>, Error> {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return Ok(None);
    };
    let Ok(meta) = file.metadata() else {
        return Ok(None);
    };
    let len = meta.len();
    lease.try_reserve(len)?;
    let Ok(cap) = usize::try_from(len) else {
        return Ok(None);
    };
    let mut bytes = Vec::with_capacity(cap);
    if file.by_ref().take(len).read_to_end(&mut bytes).is_err() {
        return Ok(None);
    }
    let mut extra = [0u8; 1];
    match file.read(&mut extra) {
        Ok(0) => Ok(Some(bytes)),
        _ => Ok(None),
    }
}

fn same_checkpoint(path: &std::path::Path, bytes: &[u8]) -> bool {
    use std::io::Read;
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
    {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0; 8192];
    bytes.chunks(buf.len()).all(|chunk| {
        let block = &mut buf[..chunk.len()];
        file.read_exact(block).is_ok() && block == chunk
    })
}

impl Runtime {
    /// The cell of `q` read with `access`, created (and not built) when absent. A graph
    /// view gives its name as `graph` and has a circuit of its own, since the nodes that
    /// it mints depend on the name.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn cell_for(
        &self,
        reg: &mut Registry,
        q: Query,
        text: &str,
        access: Option<Arc<GraphAccess>>,
        max_memory_bytes: Option<u64>,
        provenance: crate::Provenance,
        graph: Option<&str>,
        schedule: Schedule,
    ) -> Result<(Arc<Cell>, bool)> {
        let whole = whole_reason(access.as_ref()).map(str::to_string);
        let mut compiler = schedule.compiler(provenance);
        if let Some(name) = graph {
            compiler.push_str(":graph:");
            compiler.push_str(name);
        }
        let key = key_with_compiler(&compiler, &q, text, access.as_ref(), whole.as_deref());
        if let Some(c) = reg.cells.get(&key) {
            return Ok((c.clone(), false));
        }
        let inference = reg.inference.clone();
        let mode = whole
            .clone()
            .or_else(|| inference.as_ref().map(|i| i.reason().to_string()));
        // Compile the same allocation that a rebuild will plan from.
        let q = Arc::new(q);
        let compiled = graphs::compile_for(&q, graph, mode.as_deref())?;
        let history = Arc::new(Mutex::new(HistoryBuf::default()));
        let mut circuit = Circuit::new(compiled, access);
        circuit.set_provenance(provenance)?;
        circuit.set_runtime_pool(self.pool.clone(), self.circuit_parent());
        circuit.set_local_limit(max_memory_bytes);
        circuit.set_reclaim_external(Some(Slot::history_reclaim_hook(&history)));
        if inference.is_some()
            && graph.is_none()
            && circuit.access.as_ref().is_none_or(|a| a.reads_everything())
        {
            circuit.inferred_query = Some(q.clone());
        }
        circuit.inference = inference;
        circuit.aggregate_errors = Some(reg.aggregate_errors);
        let info = Info {
            publication: None,
            status: Status::Building,
            mode_gen: reg.mode_gen,
            applied: 0,
            rows: 0,
            bytes: 0,
            published_bytes: 0,
            passes: 0,
            skipped: 0,
            pass_time: Duration::ZERO,
            recompute_time: Duration::ZERO,
            columns: circuit.columns(),
            plan: circuit.plan(),
            whole: mode,
        };
        let vars: Arc<[String]> = circuit.columns().into();
        let cell = Arc::new(Cell {
            key,
            state: Arc::new(Mutex::new(Slot {
                query: q,
                query_text_bytes: text.len(),
                graph: graph.map(Arc::from),
                whole,
                vars,
                history,
                subs: Vec::new(),
                view_limits: FxHashMap::default(),
                rebased: false,
                mode_gen: reg.mode_gen,
                retirement: None,
                circuit,
            })),
            info: Mutex::new(info),
            schedule,
            discarded: AtomicBool::new(false),
            pending: AtomicUsize::new(0),
        });
        reg.cells.insert(key, cell.clone());
        Ok((cell, true))
    }

    /// Attach view `name` to its circuit, loading its newest checkpoint into a new one.
    pub(super) fn attach(
        &self,
        store: &Store,
        reg: &mut Registry,
        name: &str,
        retired: &mut Vec<MemoryLease>,
    ) -> Result<()> {
        self.attach_persisting(store, reg, name, retired, |_| Ok(()))
    }

    pub(super) fn attach_persisting(
        &self,
        store: &Store,
        reg: &mut Registry,
        name: &str,
        retired: &mut Vec<MemoryLease>,
        persist: impl FnOnce(&ViewDef) -> Result<()>,
    ) -> Result<()> {
        let (install, host) = self.current_install();
        let host = host.ok_or_else(|| {
            crate::error(
                "views-unavailable",
                "the views of this dataset have not started",
            )
        })?;
        let Some(entry) = reg.views.get_mut(name) else {
            return Ok(());
        };
        if entry.cell.is_some() || entry.suspended.is_some() {
            return Ok(());
        }
        // the principal is resolved under this host below, whether or not it attaches
        entry.resolved_under = install;
        let entry = &*entry;
        // checked again on every attach, since a change of the host's epoch or a
        // rebuild clears the error
        if let Some(e) = entry.refusal() {
            persist(&entry.def)?;
            let entry = reg.views.get_mut(name).expect("checked above");
            entry.error = Some(e);
            return Ok(());
        }
        if self.branch.get().is_none() && !branches::selected(&entry.def, BRANCH) {
            persist(&entry.def)?;
            reg.views.get_mut(name).unwrap().suspended = Some("branch-excluded".into());
            return Ok(());
        }
        let def = entry.def.clone();
        if def.is_graph() && !def.declassifies() && host.restricts_reads() {
            persist(&def)?;
            reg.views.get_mut(name).unwrap().suspended = Some(graphs::declassify_reason());
            return Ok(());
        }
        let text = Self::view_text(host.as_ref(), &def)?;
        let q = self.parse(host.as_ref(), &text)?;
        let access = graphs::view_access(host.as_ref(), name, &def)?;
        let schedule = Schedule::of(&def);
        if schedule.at_commit() {
            at_commit::check(
                &q,
                access.as_ref(),
                reg.inference.as_deref(),
                &store.snapshot(),
            )?;
        }
        let (cell, new) = self.cell_for(
            reg,
            q,
            &text,
            access.clone(),
            Some(def.memory_bytes),
            def.provenance.into(),
            def.is_graph().then_some(name),
            schedule,
        )?;
        let attached = {
            let mut st = cell.state.lock();
            let was_empty = st.view_limits.is_empty();
            let previous = st.view_limits.insert(
                name.to_string(),
                (
                    def.memory_bytes,
                    usize::try_from(def.keep_commits).unwrap_or(usize::MAX),
                ),
            );
            st.recompute_local_limit();
            let result = if was_empty {
                st.circuit
                    .attach_version_pool(self.published_views.clone(), || persist(&def))
            } else {
                persist(&def)
            };
            if result.is_err() {
                if let Some(previous) = previous {
                    st.view_limits.insert(name.to_string(), previous);
                } else {
                    st.view_limits.remove(name);
                }
                st.recompute_local_limit();
            } else if was_empty {
                let mut info = cell.info.lock();
                info.publication = support::Publication::capture(&st.circuit);
                info.bytes = st.circuit.bytes();
                info.published_bytes = st.circuit.published_bytes();
            }
            retired.extend(st.circuit.drain_retired());
            result
        };
        if let Err(error) = attached {
            if new {
                reg.cells.remove(&cell.key);
            }
            return Err(error);
        }
        if new {
            self.ensure_subscription(store);
            if let Some(root) = self.state_root() {
                self.recover(
                    store,
                    &cell,
                    &views::dir(root, name).join(BRANCH),
                    name,
                    retired,
                );
            }
        }
        let entry = reg.views.get_mut(name).expect("checked above");
        entry.cell = Some(cell);
        entry.access = access;
        entry.error = None;
        if schedule.at_commit() {
            store.set_commit_views(self.me.clone());
            self.list_commit_cells(reg);
        }
        // decisions on who reads the view follow its principal's current grants
        self.auth.clear();
        Ok(())
    }

    /// Load the newest checkpoint of a view that this release reads into `cell`.
    pub(super) fn recover(
        &self,
        store: &Store,
        cell: &Cell,
        dir: &std::path::Path,
        name: &str,
        retired: &mut Vec<MemoryLease>,
    ) {
        let snap = store.snapshot();
        let mut files = persist::list(dir);
        // A checkpoint is immutable. Link the exact fork point, then let
        // atomic rename and pruning on either branch diverge independently.
        // A missing file, incompatible grant, or cross-device fork rebuilds.
        let fork = store.branch_from().filter(|_| self.branch.get().is_some());
        let mut fork_target = None;
        if files.is_empty()
            && let Some(from) = fork.as_ref()
            && let Some(root) = self.branch.get().and_then(|b| b.fork_root.as_deref())
        {
            let file = persist::file_name(from.seq);
            let source = views::dir(root, name).join(BRANCH).join(&file);
            let target = dir.join(file);
            if source.symlink_metadata().is_ok_and(|m| m.is_file()) {
                fork_target = Some(target);
                files.push((from.seq, source));
            }
        }
        if files.is_empty() {
            return;
        }
        let (kind, schema_bound) = {
            let mut st = cell.state.lock();
            if st
                .circuit
                .prepare_inference(&snap, &self.control())
                .is_err()
            {
                return;
            }
            (
                persist::view_kind(st.circuit.has_fixpoint()),
                st.circuit.inferred_query.is_some()
                    && st
                        .circuit
                        .inference
                        .as_ref()
                        .is_some_and(|inf| inf.rdfs.is_some()),
            )
        };
        for (commit, path) in files {
            if schema_bound && commit != snap.commit {
                continue;
            }
            let mut file_lease = super::super::budget::ScratchLease::new_pool_only(Some(
                cell.state.lock().circuit.budget_handle(),
            ));
            let bytes = match read_bounded_file(&path, &mut file_lease) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    drop(file_lease);
                    continue;
                }
                Err(e) => {
                    tracing::warn!(
                        target: "sparkles::incr::runtime",
                        "view {name}: checkpoint {}: {e}; the view is built again",
                        path.display()
                    );
                    drop(file_lease);
                    continue;
                }
            };
            let (h, body) = match persist::decode_as(kind, &bytes) {
                Ok(x) => x,
                Err(e) => {
                    tracing::warn!(
                        target: "sparkles::incr::runtime",
                        "view {name}: checkpoint {}: {e}; it is left in place",
                        path.display()
                    );
                    drop(bytes);
                    drop(file_lease);
                    continue;
                }
            };
            let mut loaded = false;
            {
                let mut st = cell.state.lock();
                let restricted = st
                    .circuit
                    .access
                    .as_ref()
                    .is_some_and(|a| !a.reads_everything());
                let (snap_gen, snap_ev) = if restricted {
                    snap.evidence_visibility_stamp()
                } else {
                    (snap.managed_generation(), None)
                };
                let commit_ok = if restricted && snap_ev.is_some() {
                    // Checkpoints do not store the build-time evidence mask.
                    commit == snap.commit
                        && !st.circuit.access.as_deref().is_some_and(support::patterned)
                } else {
                    commit <= snap.commit
                };
                if snap_ev.as_deref() != Some("unavailable")
                    && h.commit == commit
                    && (h.dataset == self.dataset
                        || (!restricted
                            && fork.as_ref().is_some_and(|from| {
                                from.branch_id == h.dataset && from.seq == commit
                            })))
                    && h.fingerprint
                        == st.fingerprint(cell.key, snap.union_default_graph, snap_ev.as_deref())
                    && commit_ok
                {
                    match st
                        .circuit
                        .decode_with_input_charged(body, &snap)
                        .and_then(|()| st.circuit.set_applied(h.commit))
                    {
                        Ok(()) => {
                            st.circuit.set_evidence_stamp(crate::live::EvidenceStamp {
                                managed_gen: snap_gen,
                                key: snap_ev,
                                order: None,
                            });
                            self.seen.fetch_max(h.commit, Ordering::AcqRel);
                            self.counters.loaded.fetch_add(1, Ordering::Relaxed);
                            let mut info = cell.info.lock();
                            info.status = Status::Ready;
                            if st.circuit.inferred_plan {
                                info.whole = None;
                            }
                            info.applied = h.commit;
                            info.publication = support::Publication::capture(&st.circuit);
                            info.rows = st.circuit.result.total().max(0) as u64;
                            info.bytes = st.circuit.bytes();
                            info.published_bytes = st.circuit.published_bytes();
                            tracing::info!(
                                target: "sparkles::incr::runtime",
                                "view {name}: loaded its state at commit {}; {} commits to apply",
                                h.commit,
                                snap.commit - h.commit
                            );
                            loaded = true;
                        }
                        Err(e) => {
                            tracing::warn!(
                                target: "sparkles::incr::runtime",
                                "view {name}: checkpoint {}: {e}; the view is built again",
                                path.display()
                            );
                            st.circuit.clear_state();
                        }
                    }
                }
            }
            // Drop the raw checkpoint buffer strictly before releasing `file_lease`.
            // Keep retired leases in `BudgetState::retired` across retry iterations so
            // subsequent checkpoints can recycle freed credit without hitting `QueryPool`.
            if loaded {
                // Validate the parent checkpoint, including its fingerprint
                // and body, before creating any child files. Parent checkpoints
                // are immutable, but a rebuild can replace the same path.
                if let Some(target) = &fork_target {
                    let _ = store.with_sidecar_write_fence(|_| {
                        if std::fs::create_dir_all(dir).is_ok()
                            && std::fs::hard_link(&path, target).is_ok()
                            && !same_checkpoint(target, &bytes)
                        {
                            let _ = std::fs::remove_file(target);
                        }
                        Ok(())
                    });
                }
                break;
            }
        }
        retired.extend(cell.state.lock().circuit.drain_retired());
    }

    pub(super) fn attach_pending(&self, store: &Store) {
        self.attach_where(store, |_| true);
    }

    /// Attach the views that `which` selects.
    pub(super) fn attach_where(&self, store: &Store, which: impl Fn(&ViewDef) -> bool) {
        if !self.has_host() {
            return;
        }
        self.refresh_mode();
        let mut deferred = DeferredDrops::default();
        {
            let mut reg = self.reg.lock();
            let (install, Some(host)) = self.current_install() else {
                return;
            };
            let epoch = host.epoch();
            let reloaded = self.host_epoch.swap(epoch, Ordering::AcqRel) != epoch;
            // Grants may have changed under a new policy, for every view, or with
            // another host, whatever the epochs, for the views an older host resolved:
            // those whose principal the new host resolves to other grants, or that
            // failed to attach, attach again.
            let mut cleared = false;
            for (name, e) in reg.views.iter_mut() {
                if e.cell.is_none() && e.error.is_none() {
                    continue;
                }
                let stale = reloaded
                    || (e.resolved_under != install
                        && !(e.cell.is_some()
                            && !(e.def.is_graph()
                                && !e.def.declassifies()
                                && host.restricts_reads())
                            && graphs::view_access(host.as_ref(), name, &e.def)
                                .is_ok_and(|a| a == e.access)));
                if !stale {
                    e.resolved_under = install;
                    continue;
                }
                if !cleared {
                    self.auth.clear();
                    cleared = true;
                }
                e.error = None;
                if let Some(c) = e.cell.take() {
                    c.release_view(name, &mut deferred.retired);
                    deferred.cells.push(c);
                }
            }
            if reloaded && !cleared {
                self.auth.clear();
            }
            let pending: Vec<String> = reg
                .views
                .iter()
                .filter(|(_, e)| e.cell.is_none() && e.suspended.is_none() && e.error.is_none())
                .filter(|(_, e)| which(&e.def))
                .map(|(n, _)| n.clone())
                .collect();
            for name in pending {
                if let Err(e) = self.attach(store, &mut reg, &name, &mut deferred.retired) {
                    tracing::warn!(target: "sparkles::incr::runtime", "view {name}: {e}");
                    if let Some(entry) = reg.views.get_mut(&name) {
                        entry.error = Some(super::round::public_failure(&e));
                    }
                }
            }
            if !deferred.cells.is_empty() {
                self.list_commit_cells(&reg);
            }
        }
        drop(deferred);
    }

    /// Sample the host outside runtime locks and publish the result in observation order.
    pub(super) fn refresh_mode(&self) {
        loop {
            #[cfg(test)]
            {
                let hook = self.before_mode_host_hook.lock().clone();
                if let Some(hook) = hook {
                    hook();
                }
            }
            let (seq, Some(host)) = self.current_host() else {
                return;
            };
            let sample = self.next_mode_sample.fetch_add(1, Ordering::Relaxed) + 1;
            let now = host.inference();
            let errors = host.aggregate_errors();
            let mut reg = self.reg.lock();
            if self.host_seq() != seq {
                continue;
            }
            if (seq, sample) <= (reg.host_seq, reg.mode_sample) {
                return;
            }
            reg.mode_sample = sample;
            reg.host_seq = seq;
            if !Inference::same(reg.inference.as_deref(), now.as_ref())
                || errors != reg.aggregate_errors
            {
                let now = now.map(Arc::new);
                tracing::info!(
                    target: "sparkles::incr::runtime",
                    "the dataset's inference ({}) or aggregate errors ({errors}) changed: {} circuits evaluate again",
                    now.as_ref().map_or("none", |i| i.reason()),
                    reg.cells.len()
                );
                reg.mode_gen += 1;
                reg.inference = now;
                reg.aggregate_errors = errors;
                self.mode_gen.store(reg.mode_gen, Ordering::Release);
                let boundary = self.seen.load(Ordering::Acquire);
                self.switched.fetch_max(boundary, Ordering::AcqRel);
            }
            return;
        }
    }

    /// Whether a newer mode generation has been recorded, a replacement host was
    /// installed, or the installed host reports a different inference or aggregate-error
    /// setting than `target`.
    pub(super) fn mode_changed_since(&self, target: &TargetMode) -> bool {
        if !self.mode_is_current(target.generation, target.host_seq) {
            return true;
        }
        let (seq, Some(host)) = self.current_host() else {
            return false;
        };
        let inference = host.inference();
        let errors = host.aggregate_errors();
        seq != target.host_seq
            || !self.mode_is_current(target.generation, seq)
            || errors != target.aggregate_errors
            || !Inference::same(target.inference.as_deref(), inference.as_ref())
    }

    pub(super) fn mode_is_current(&self, generation: u64, host_seq: u64) -> bool {
        self.mode_gen.load(Ordering::Acquire) == generation && self.host_seq() == host_seq
    }

    /// The published target and any cells whose mode generation lags behind it.
    pub(super) fn lagging_cells(&self, reg: &mut Registry) -> (TargetMode, Vec<Arc<Cell>>) {
        let target = reg.target_mode();
        if reg.switched_gen < reg.mode_gen {
            let lagging: Vec<Arc<Cell>> = reg
                .cells
                .values()
                .filter(|cell| cell.info.lock().mode_gen < reg.mode_gen)
                .cloned()
                .collect();
            if lagging.is_empty() {
                reg.switched_gen = reg.mode_gen;
            }
            (target, lagging)
        } else {
            (target, Vec::new())
        }
    }

    /// Advance `reg.switched_gen` when every cell has reached `target_gen`.
    pub(super) fn mark_mode_switched(&self, target_gen: u64) {
        let mut reg = self.reg.lock();
        if reg.mode_gen == target_gen
            && reg.switched_gen < target_gen
            && reg
                .cells
                .values()
                .all(|cell| cell.info.lock().mode_gen >= target_gen)
        {
            reg.switched_gen = target_gen;
        }
    }

    /// Recompile `cell` for `target` when its mode generation lags behind `target`.
    /// Caller holds `cell.state` and must NOT hold `self.reg`.
    pub(super) fn switch_cell(
        &self,
        cell: &Cell,
        st: &mut Slot,
        target: &TargetMode,
        deferred: &mut DeferredDrops,
    ) -> bool {
        if st.mode_gen >= target.generation || st.pending_retirement().is_some() {
            return false;
        }
        let completion = Arc::new(RetirementCompletion {
            owner: std::thread::current().id(),
            released: std::sync::OnceLock::new(),
        });
        st.retirement = Some(completion.clone());
        deferred.retirements.push(Retirement {
            completion,
            kick: self.kick.clone(),
        });
        // Every event of the old mode carries a commit at most `seen`, or at most the
        // commit of a circuit whose pass was in flight, which the state lock waited for.
        let boundary = self.seen.load(Ordering::Acquire).max(st.circuit.applied);
        self.switched.fetch_max(boundary, Ordering::AcqRel);
        st.mode_gen = target.generation;
        let fresh = st.fresh(target.inference.clone());
        let c = match fresh {
            Ok(mut c) => {
                c.aggregate_errors = Some(target.aggregate_errors);
                c
            }
            Err(e) => {
                self.fail_at_mode_gen(cell, st, &e, Some(target.generation), deferred);
                deferred.retired.extend(st.circuit.drain_retired());
                return true;
            }
        };
        // The old result stays, for the first evaluation in the new mode to be compared
        // with; transfer the existing budget without a 2x reservation peak, and drop the
        // old operators outside all locks before returning their credit.
        let mut old = std::mem::replace(&mut st.circuit, c);
        st.circuit.result = std::mem::take(&mut old.result);
        st.circuit.terms = std::mem::take(&mut old.terms);
        st.circuit.snap = old.snap.take();
        st.circuit.applied = old.applied;
        st.circuit.version = old.version.take();
        st.circuit.set_evidence_stamp(old.take_evidence_stamp());
        let (pool, budget) = old.take_budget();
        st.circuit.install_budget(pool, budget);
        st.circuit.shrink_budget_state();
        // Diffs of the old mode do not lead to rows of the new one.
        st.clear_history();
        deferred.retired.extend(st.circuit.drain_retired());
        deferred.circuits.push(old);
        st.rebased = true;
        let mut info = cell.info.lock();
        info.mode_gen = target.generation;
        info.plan = st.circuit.plan();
        info.whole = st.whole_reason(target.inference.as_deref());
        if info.status == Status::Ready {
            info.status = Status::Building;
            info.rows = 0;
        }
        true
    }

    /// Try to switch each lagging cell without blocking on any circuit whose pass is
    /// running. Returns whether any cell was busy and left for the worker.
    pub(super) fn try_switch_cells(
        &self,
        cells: &[Arc<Cell>],
        target: &TargetMode,
        deferred: &mut DeferredDrops,
    ) -> bool {
        let mut any_busy = false;
        for cell in cells {
            if let Some(mut st) = cell.state.try_lock() {
                any_busy |= st.pending_retirement().is_some();
                self.switch_cell(cell, &mut st, target, deferred);
            } else {
                any_busy = true;
            }
        }
        any_busy
    }

    /// Record any change of the host's mode and switch every idle circuit outside the
    /// registry lock, leaving any busy circuit for the worker so callers never block on
    /// an unrelated running pass.
    pub(super) fn sync_mode_nonblocking(&self) {
        if !self.has_host() {
            return;
        }
        self.refresh_mode();
        let mut deferred = DeferredDrops::default();
        let (target, lagging) = {
            let mut reg = self.reg.lock();
            self.lagging_cells(&mut reg)
        };
        if !lagging.is_empty() {
            let any_busy = self.try_switch_cells(&lagging, &target, &mut deferred);
            drop(deferred);
            if !any_busy {
                self.mark_mode_switched(target.generation);
            }
            self.kick();
        }
    }
}

#[cfg(test)]
#[path = "attach_tests.rs"]
mod switch_tests;
