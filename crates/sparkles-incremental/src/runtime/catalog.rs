//! Defining, listing and removing views (spec F13 §2.1).

use super::*;

/// One evaluation of a view from scratch, which a definition or a rebuild asks for. A
/// later one of the same view is another build, also with the same definition, so
/// [`Runtime::cancel_build`] never stops it in place of this one. It keeps how the
/// evaluation ended, whatever happens to the view afterwards.
#[derive(Clone, Debug, Default)]
pub struct ViewBuild(Arc<std::sync::OnceLock<ViewInfo>>);

impl ViewBuild {
    pub(super) fn is(&self, other: &ViewBuild) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// The view as it was when the evaluation ended, `None` while it goes on. It changes
    /// under the registry's lock only.
    pub(super) fn ended(&self) -> Option<&ViewInfo> {
        self.0.get()
    }

    /// Record that the evaluation ended with `info`, unless it ended before.
    pub(super) fn end(&self, mut info: ViewInfo) {
        info.plan = None;
        let _ = self.0.set(info);
    }

    /// Record that the evaluation, whose view is `info`, ends for `reason` without a
    /// result.
    fn abandon(&self, mut info: ViewInfo, reason: &str) {
        info.state = ViewState::Suspended {
            reason: reason.to_string(),
        };
        self.end(info);
    }
}

/// Why an evaluation ended that a new definition or a rebuild replaced.
const SUPERSEDED: &str =
    "superseded: the view was defined again or rebuilt before its evaluation finished";

impl ViewEntry {
    pub(super) fn resume(&mut self) {
        self.build = ViewBuild::default();
        self.suspended = None;
        self.error = None;
        self.output.forget();
        if let Some(c) = &self.cell {
            c.info.lock().status = Status::Building;
        }
    }

    /// Stop the view until a rebuild, for `reason`, and detach it from its circuit.
    pub(super) fn suspend(&mut self, name: &str, reason: String, deferred: &mut DeferredDrops) {
        self.suspended = Some(reason);
        self.output.forget();
        if let Some(c) = self.cell.take() {
            c.release_view(name, &mut deferred.retired);
            deferred.cells.push(c);
        }
    }
}

impl Runtime {
    /// Define or replace view `name` (spec F13 §2.1) and attach it; the first
    /// evaluation runs on the next round. Returns the view with its plan.
    pub fn put(&self, store: &Store, name: &str, def: ViewDef) -> Result<ViewInfo> {
        self.put_authorized(store, name, def, |_| Ok(()))
    }

    /// Check branch authority against the registered definition under the
    /// same lock as the mutation, including any selectors being removed.
    #[doc(hidden)]
    pub fn put_authorized(
        &self,
        store: &Store,
        name: &str,
        def: ViewDef,
        authorize: impl Fn(&ViewDef) -> Result<()>,
    ) -> Result<ViewInfo> {
        self.put_build(store, name, def, authorize)
            .map(|(info, _)| info)
    }

    /// [`put_authorized`](Self::put_authorized), also returning the evaluation that it
    /// started, for [`cancel_build`](Self::cancel_build).
    #[doc(hidden)]
    pub fn put_build(
        &self,
        store: &Store,
        name: &str,
        def: ViewDef,
        authorize: impl Fn(&ViewDef) -> Result<()>,
    ) -> Result<(ViewInfo, ViewBuild)> {
        self.put_build_conditional(store, name, def, authorize, false)
    }

    /// A create-only request must still find an empty slot at publication.
    #[doc(hidden)]
    pub fn put_build_conditional(
        &self,
        store: &Store,
        name: &str,
        def: ViewDef,
        authorize: impl Fn(&ViewDef) -> Result<()>,
        create_only: bool,
    ) -> Result<(ViewInfo, ViewBuild)> {
        let replace = |existing: &ViewDef| {
            if create_only {
                return Err(crate::error("view-exists", "view already exists"));
            }
            authorize(existing)
        };
        // Cleanup that is queued under `publish` runs after it is released.
        let _operation = Operation::enter();
        // Only a change of a graph view waits for the store's writer, so the others keep
        // working while a capture holds it. A definition that became a graph view
        // meanwhile starts again.
        loop {
            // no waiter of the pool is called back under `publish`, which it may wait for
            let done = QueryPool::with_deferred_release_wakes(|| {
                let serial =
                    (def.is_graph() || self.is_graph_view(name)).then(|| self.publish.lock());
                self.put_serialized(
                    store,
                    name,
                    def.clone(),
                    (&authorize, &replace),
                    serial.is_some(),
                )
            })?;
            if let Some(done) = done {
                return Ok(done);
            }
        }
    }

    /// [`put_build`](Self::put_build) while `serial` says whether the caller
    /// holds `publish`. `None` when the change needs it and the caller does not.
    fn put_serialized(
        &self,
        store: &Store,
        name: &str,
        def: ViewDef,
        (authorize, replace): (
            &impl Fn(&ViewDef) -> Result<()>,
            &impl Fn(&ViewDef) -> Result<()>,
        ),
        serial: bool,
    ) -> Result<Option<(ViewInfo, ViewBuild)>> {
        self.main_only()?;
        if !views::valid_name(name) {
            return Err(crate::error(
                "invalid-view",
                format!("{name:?} cannot name a view: use letters, digits, '_' and '-'"),
            ));
        }
        def.check()?;
        authorize(&def)?;
        // what a backup can restore: a larger definition is refused here, not there
        let size = views::to_bytes(&def, None)?.len() as u64;
        let max = sparkles_core::formats::MAX_DEFINITION_BYTES;
        if size > max {
            return Err(crate::error(
                "invalid-view",
                format!("the definition is {size} bytes, larger than {max}"),
            ));
        }
        let host = self.host()?;
        let text = Self::view_text(host.as_ref(), &def)?;
        let q = self.parse(host.as_ref(), &text)?;
        if matches!(q, Query::Ask { .. } | Query::Describe { .. }) {
            return Err(crate::error(
                "invalid-view",
                "a view is a SELECT or CONSTRUCT query",
            ));
        }
        let output = def.output_graph(name);
        if output.is_some() && !matches!(q, Query::Construct { .. }) {
            return Err(crate::error(
                "invalid-view",
                "a graph view is a CONSTRUCT query",
            ));
        }
        let access = graphs::view_access(host.as_ref(), name, &def)?;
        graphs::compile_for(
            &q,
            output.is_some().then_some(name),
            whole_reason(access.as_ref()),
        )?;
        if output.is_some() && !def.declassifies() && host.restricts_reads() {
            return Err(graphs::declassify_error());
        }
        if let Some(old) = self.reg.lock().views.get(name) {
            replace(&old.def)?;
        }
        let reserved = match &output {
            Some(graph) => Some(self.reserve_output(store, name, &def, graph)?),
            None => None,
        };
        let mut old_output = None;
        let mut deferred = DeferredDrops::default();
        let mut need_gc = false;
        self.refresh_mode();
        let (res, build, target, lagging) = {
            let mut reg = self.reg.lock();
            let checked = reg.writable().and_then(|()| match reg.views.get(name) {
                Some(old) => {
                    old_output = old.def.output_graph(name);
                    replace(&old.def)
                }
                None => Ok(()),
            });
            if let Err(e) = checked {
                drop(reg);
                if let (Some(graph), Some(before)) = (&output, &reserved) {
                    self.restore_output(store, name, graph, before);
                }
                return Err(e);
            }
            if old_output.is_some() && !serial {
                return Ok(None);
            }
            let (target, lagging) = self.lagging_cells(&mut reg);
            // a new definition is the operator's: it runs, and no longer waits for a check
            let former = self.unfinished(&reg, name);
            let entry = ViewEntry::new(name, def, None);
            let build = entry.build.clone();
            let old = reg.views.insert(name.to_string(), entry);
            let result =
                self.attach_persisting(store, &mut reg, name, &mut deferred.retired, |def| {
                    if let Some(root) = &self.root {
                        store.failpoint("view-definition-writing");
                        views::write(root, name, def)?;
                    }
                    Ok(())
                });
            if result.is_err() {
                reg.views.remove(name).expect("staged definition");
                if let Some(old) = old {
                    reg.views.insert(name.to_string(), old);
                }
            } else {
                if let Some((former, info)) = former {
                    former.abandon(info, SUPERSEDED);
                }
                self.list_commit_cells(&reg);
                if let Some(cell) = old.and_then(|entry| entry.cell)
                    && !reg.views[name]
                        .cell
                        .as_ref()
                        .is_some_and(|new| Arc::ptr_eq(new, &cell))
                {
                    need_gc = cell.release_view(name, &mut deferred.retired) == 0;
                    deferred.cells.push(cell);
                }
                *self.defs.write() = reg.defs();
            }
            (result, build, target, lagging)
        };
        let any_busy = if !lagging.is_empty() {
            self.try_switch_cells(&lagging, &target, &mut deferred)
        } else {
            false
        };
        Operation::after(move || drop(deferred));
        if !lagging.is_empty() && !any_busy {
            self.mark_mode_switched(target.generation);
        }
        if need_gc {
            self.gc();
        }
        if let Err(e) = res {
            if let (Some(graph), Some(before)) = (&output, &reserved) {
                self.restore_output(store, name, graph, before);
            }
            return Err(e);
        }
        self.notify_branches();
        if serial {
            // a graph the view wrote before becomes an ordinary one, now that the new
            // definition is durable
            if old_output.is_some() && old_output != output {
                self.settle_followers();
            }
            self.keep_output(store, name, output.as_deref());
        }
        self.kick();
        self.get(store, name).map(|info| Some((info, build)))
    }

    /// Remove the table view `name` and its state. A graph view also gives up its graph,
    /// which [`remove`](Self::remove) does.
    pub fn delete(&self, name: &str) -> Result<()> {
        self.delete_authorized(name, |_| Ok(()))
    }

    /// Check branch authority against the registered definition under the
    /// same lock as the mutation, including any selectors being removed.
    #[doc(hidden)]
    pub fn delete_authorized(
        &self,
        name: &str,
        authorize: impl Fn(&ViewDef) -> Result<()>,
    ) -> Result<()> {
        self.delete_installed(name, None, authorize).map(drop)
    }

    /// [`delete_authorized`](Self::delete_authorized), also of a graph view when
    /// `revision` names its installation. That caller holds `publish` and releases the
    /// graph. Returns `false`, having removed nothing, when another definition replaced
    /// that installation.
    pub(super) fn delete_installed(
        &self,
        name: &str,
        revision: Option<&Arc<()>>,
        authorize: impl Fn(&ViewDef) -> Result<()>,
    ) -> Result<bool> {
        self.main_only()?;
        let _operation = Operation::enter();
        let mut deferred = DeferredDrops::default();
        let mut need_gc = false;
        {
            let mut reg = self.reg.lock();
            reg.writable()?;
            let old = reg.views.get(name).ok_or_else(|| not_found(name))?;
            authorize(&old.def)?;
            if revision.is_some_and(|r| !Arc::ptr_eq(r, &old.revision)) {
                return Ok(false);
            }
            if old.def.is_graph() && revision.is_none() {
                return Err(crate::error(
                    "view-graph",
                    format!("the view {name:?} reserves a graph; remove it through its dataset"),
                ));
            }
            if let Some(root) = &self.root {
                views::remove(root, name)?;
            }
            if let Some((build, info)) = self.unfinished(&reg, name) {
                build.abandon(
                    info,
                    "removed: the view was deleted before its evaluation finished",
                );
            }
            let old = reg.views.remove(name).expect("checked above");
            self.auth.clear();
            self.list_commit_cells(&reg);
            if let Some(c) = old.cell {
                need_gc = c.release_view(name, &mut deferred.retired) == 0;
                deferred.cells.push(c);
            }
            *self.defs.write() = reg.defs();
        }
        Operation::after(move || drop(deferred));
        if need_gc {
            self.gc();
        }
        self.notify_branches();
        self.kick();
        Ok(true)
    }

    /// Evaluate view `name` again from scratch on the next round, lifting a
    /// suspension. A restored or cloned view resumes: it attaches on the next round,
    /// which resolves its principal and its stored query under the current policy.
    pub fn rebuild(&self, name: &str) -> Result<()> {
        self.rebuild_authorized(name, |_| Ok(()))
    }

    /// Check branch authority against the registered definition under the
    /// same lock as the mutation, including any selectors being removed.
    #[doc(hidden)]
    pub fn rebuild_authorized(
        &self,
        name: &str,
        authorize: impl Fn(&ViewDef) -> Result<()>,
    ) -> Result<()> {
        self.rebuild_build(name, authorize).map(drop)
    }

    /// [`rebuild_authorized`](Self::rebuild_authorized), also returning the evaluation
    /// that it asked for, for [`cancel_build`](Self::cancel_build).
    #[doc(hidden)]
    pub fn rebuild_build(
        &self,
        name: &str,
        authorize: impl Fn(&ViewDef) -> Result<()>,
    ) -> Result<ViewBuild> {
        self.main_only()?;
        let _operation = Operation::enter();
        let mut reg = loop {
            let reg = self.reg.lock();
            let e = reg.view(name)?;
            authorize(&e.def)?;
            if !(e.def.is_graph() && self.committing.load(Ordering::Acquire)) {
                break reg;
            }
            // the round that commits the graph records its result first
            drop(reg);
            drop(self.publish.lock());
        };
        let e = reg.views.get_mut(name).expect("found above");
        // a resumed view's definition is written as it runs, durably, before the
        // suspension is lifted
        if e.paused && e.failed.is_some() {
            // Resuming the placeholder would overwrite the only association
            // with the saved bytes. A failed definition needs a replacement.
            e.def.check()?;
        }
        if e.paused {
            if let Some(root) = &self.root {
                views::write(root, name, &e.def)?;
            }
            e.paused = false;
        }
        if let Some((former, info)) = self.unfinished(&reg, name) {
            former.abandon(info, SUPERSEDED);
        }
        let e = reg.views.get_mut(name).expect("found above");
        e.resume();
        let (revision, build) = (e.revision.clone(), e.build.clone());
        drop(reg);
        #[cfg(test)]
        if let Some(hook) = self.before_rebuild_propagation_hook.lock().take() {
            hook();
        }
        self.propagate(None, Some((name, &revision)));
        self.kick();
        Ok(build)
    }

    /// The current evaluation of view `name` and its view, if it goes on. One that has
    /// ended is recorded, so call this before a change that hides how it ended.
    fn unfinished(&self, reg: &Registry, name: &str) -> Option<(ViewBuild, ViewInfo)> {
        let e = reg.views.get(name)?;
        if e.build.ended().is_some() {
            return None;
        }
        let info = self.info(name, e, 0, reg);
        if info.state != ViewState::Building {
            e.build.end(info);
            return None;
        }
        Some((e.build.clone(), info))
    }

    /// Record how the evaluations ended that a round finished, before a later round or
    /// change gives their views another state.
    pub(super) fn settle_builds(&self, reg: &Registry) {
        for name in reg.views.keys() {
            drop(self.unfinished(reg, name));
        }
    }

    pub(super) fn info(&self, name: &str, e: &ViewEntry, head: u64, reg: &Registry) -> ViewInfo {
        let snapshot = e.cell.as_ref().map(|cell| cell.info.lock().clone());
        self.info_from_snapshot(name, e, head, reg, snapshot)
    }

    fn info_from_snapshot(
        &self,
        name: &str,
        e: &ViewEntry,
        head: u64,
        reg: &Registry,
        snapshot: Option<cell::Info>,
    ) -> ViewInfo {
        let mut v = ViewInfo {
            name: name.to_string(),
            definition: e.def.clone(),
            state: ViewState::Building,
            commit: None,
            output_graph: e.def.output_graph(name),
            output_commit: e.output.commit,
            columns: Vec::new(),
            rows: 0,
            state_bytes: 0,
            passes: 0,
            skipped: 0,
            pass_ms: 0.0,
            recompute_ms: 0.0,
            evaluation: None,
            evaluation_reason: None,
            plan: None,
        };
        if let Some(why) = &e.suspended {
            v.state = ViewState::Suspended {
                reason: why.clone(),
            };
        } else if let Some(err) = &e.error {
            v.state = ViewState::Failed {
                code: super::round::VIEW_FAILED.into(),
                error: err.clone(),
            };
        }
        let Some(i) = snapshot else {
            return v;
        };
        let stale_mode = !self.mode_is_current(i.mode_gen, reg.host_seq);
        if i.status_ready() && !stale_mode {
            v.commit = Some(i.applied);
        }
        v.columns = i.columns;
        let whole = if stale_mode {
            whole_reason(e.access.as_ref())
                .map(str::to_string)
                .or_else(|| reg.inference.as_ref().map(|inf| inf.reason().to_string()))
        } else {
            i.whole
        };
        v.evaluation = Some(if whole.is_some() {
            crate::ops::Mode::Recompute
        } else {
            crate::ops::Mode::Incremental
        });
        v.evaluation_reason = whole;
        v.plan = (!stale_mode).then_some(i.plan);
        v.rows = if stale_mode { 0 } else { i.rows };
        v.state_bytes = i.bytes;
        v.passes = i.passes;
        v.skipped = i.skipped;
        v.pass_ms = i.pass_time.as_secs_f64() * 1e3;
        v.recompute_ms = i.recompute_time.as_secs_f64() * 1e3;
        v.state = match i.status {
            _ if stale_mode => ViewState::Building,
            Status::Building => ViewState::Building,
            Status::Ready if i.applied >= head => ViewState::Current,
            Status::Ready => ViewState::Behind {
                commits: head - i.applied,
            },
            Status::Failed { code, message } if code != "view-failed" => ViewState::Suspended {
                reason: format!("{code}: {message}"),
            },
            Status::Failed { code, message } => ViewState::Failed {
                code,
                error: message,
            },
        };
        // a graph view is as current as its graph, which the round writes last
        if v.output_graph.is_some()
            && matches!(v.state, ViewState::Current | ViewState::Behind { .. })
        {
            v.commit = e.output.at();
            v.state = match v.commit {
                None => ViewState::Building,
                Some(at) if at >= head => ViewState::Current,
                Some(at) => ViewState::Behind { commits: head - at },
            };
        }
        v
    }

    /// Whether a reader with `caller` may read view `name`'s rows and what they
    /// disclose, such as their count.
    /// It writes no audit record, so that listings may ask it for every view; a read
    /// asks [`authorize_view`](Self::authorize_view).
    pub fn readable_by(&self, name: &str, caller: Option<&Arc<GraphAccess>>) -> bool {
        let (view, generation) = {
            let reg = self.reg.lock();
            match reg.views.get(name) {
                Some(e) => {
                    let info = e
                        .cell
                        .as_ref()
                        .filter(|_| caller.is_some_and(|c| c.binds_guards()))
                        .and_then(|cell| cell.info.try_lock());
                    self.view_grants(e, info.as_deref())
                }
                None => return false,
            }
        };
        self.decide_cached(name, caller, &view, generation, None, &|| Ok(()))
            .0
            .allowed()
    }

    /// View `name` with its state.
    pub fn get(&self, store: &Store, name: &str) -> Result<ViewInfo> {
        let _operation = Operation::enter();
        let head = store.snapshot().commit;
        self.sync_mode_nonblocking();
        let reg = self.reg.lock();
        let e = reg.view(name)?;
        Ok(self.info(name, e, head, &reg))
    }

    /// View `name` with its state, and whether a reader with `caller` may read its
    /// rows and what they disclose, decided on the same registry entry as the state,
    /// so that a concurrent replacement can never pair one definition's state with
    /// another's decision. It writes no audit record, as
    /// [`readable_by`](Self::readable_by).
    pub fn get_readable(
        &self,
        store: &Store,
        name: &str,
        caller: Option<&Arc<GraphAccess>>,
    ) -> Result<(ViewInfo, bool)> {
        let _operation = Operation::enter();
        let head = store.snapshot().commit;
        self.sync_mode_nonblocking();
        let (mut info, (view, generation)) = {
            let reg = self.reg.lock();
            let e = reg.view(name)?;
            {
                let snapshot = e.cell.as_ref().map(|c| c.info.lock().clone());
                let grants = self.view_grants(e, snapshot.as_ref());
                (
                    self.info_from_snapshot(name, e, head, &reg, snapshot),
                    grants,
                )
            }
        };
        #[cfg(test)]
        if let Some(hook) = self.after_info_hook.lock().clone() {
            hook();
        }
        let readable = self
            .decide_cached(name, caller, &view, generation, None, &|| Ok(()))
            .0
            .allowed();
        view.redact(&mut info, caller);
        Ok((info, readable))
    }

    /// Every view with its state, by name, each with whether a reader with `caller`
    /// may read it, decided as [`get_readable`](Self::get_readable) decides.
    pub fn list_readable(
        &self,
        store: &Store,
        caller: Option<&Arc<GraphAccess>>,
    ) -> Vec<(ViewInfo, bool)> {
        let _operation = Operation::enter();
        let head = store.snapshot().commit;
        self.sync_mode_nonblocking();
        let captured: Vec<_> = {
            let reg = self.reg.lock();
            reg.views
                .iter()
                .map(|(n, e)| {
                    let snapshot = e.cell.as_ref().map(|c| c.info.lock().clone());
                    let grants = self.view_grants(e, snapshot.as_ref());
                    (self.info_from_snapshot(n, e, head, &reg, snapshot), grants)
                })
                .collect()
        };
        #[cfg(test)]
        if let Some(hook) = self.after_info_hook.lock().clone() {
            hook();
        }
        captured
            .into_iter()
            .map(|(mut info, (view, generation))| {
                view.redact(&mut info, caller);
                let readable = self
                    .decide_cached(&info.name, caller, &view, generation, None, &|| Ok(()))
                    .0
                    .allowed();
                (info, readable)
            })
            .collect()
    }

    /// Every view with its state, by name.
    pub fn list(&self, store: &Store) -> Vec<ViewInfo> {
        let _operation = Operation::enter();
        let head = store.snapshot().commit;
        self.sync_mode_nonblocking();
        let reg = self.reg.lock();
        reg.views
            .iter()
            .map(|(n, e)| self.info(n, e, head, &reg))
            .collect()
    }

    /// The names and definitions of the views.
    pub fn definitions(&self) -> Vec<(String, ViewDef)> {
        self.reg
            .lock()
            .views
            .iter()
            .map(|(n, e)| (n.clone(), e.def.clone()))
            .collect()
    }

    /// Wait until view `name` has left `building`, at most `timeout`.
    pub fn wait_built(&self, name: &str, timeout: Duration) -> Result<ViewInfo> {
        self.wait_built_checked(name, timeout, &|| Ok(()))
    }

    /// [`wait_built`](Self::wait_built), ended early by an error of `check`, which runs
    /// before each step of the wait.
    pub fn wait_built_checked(
        &self,
        name: &str,
        timeout: Duration,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ViewInfo> {
        self.wait_state(name, None, timeout, check)
    }

    /// Wait until the evaluation `build` of view `name` has ended, as
    /// [`wait_built_checked`](Self::wait_built_checked) does, and return the view as it
    /// was then, without its plan. What happened to the view since does not matter. An
    /// evaluation that a new definition, a rebuild or a deletion ended early is returned
    /// as suspended, with that reason.
    pub fn wait_build(
        &self,
        name: &str,
        build: &ViewBuild,
        timeout: Duration,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ViewInfo> {
        self.wait_state(name, Some(build), timeout, check)
    }

    fn wait_state(
        &self,
        name: &str,
        build: Option<&ViewBuild>,
        timeout: Duration,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ViewInfo> {
        let _operation = Operation::enter();
        let until = Instant::now() + timeout;
        let mut last_info: Option<ViewInfo> = None;
        let mut final_check = false;
        loop {
            if self.is_closed() {
                return Err(crate::error("views-unavailable", "the dataset is closing"));
            }
            check()?;
            let round_start = self.round_epoch();
            let now = Instant::now();
            let reg_guard = if final_check || now >= until {
                self.reg.try_lock()
            } else {
                self.reg.try_lock_until((now + read::WAIT_STEP).min(until))
            };
            let observed = if let Some(reg) = reg_guard {
                if self.is_closed() {
                    return Err(crate::error("views-unavailable", "the dataset is closing"));
                }
                // A build that is no longer the view's has ended under this lock.
                if let Some(end) = build.and_then(ViewBuild::ended) {
                    return Ok(end.clone());
                }
                let e = reg.view(name)?;
                let snapshot = e
                    .cell
                    .as_ref()
                    .and_then(|c| c.info.try_lock().map(|i| i.clone()));
                if snapshot.is_some() || e.cell.is_none() {
                    let head = snapshot.as_ref().map_or(0, |i| i.applied);
                    let info = self.info_from_snapshot(name, e, head, &reg, snapshot);
                    // the round that commits the graph records the result itself
                    let committing = build.is_some()
                        && info.output_graph.is_some()
                        && self.committing.load(Ordering::Acquire);
                    if build.is_some() && !committing && info.state != ViewState::Building {
                        e.build.end(info.clone());
                    }
                    #[cfg(test)]
                    if let Some(hook) = self.wait_info_hook.lock().clone() {
                        hook();
                    }
                    (!committing).then_some(info)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(info) = observed {
                let ready = info.state != ViewState::Building;
                last_info = Some(info);
                if ready {
                    break;
                }
            }
            if final_check || Instant::now() >= until {
                break;
            }
            self.kick();
            let step = (Instant::now() + read::WAIT_STEP).min(until);
            #[cfg(test)]
            self.before_observer_wait(until);
            self.wait_round_after(round_start, step);
            final_check = Instant::now() >= until;
        }
        #[cfg(test)]
        fire_wait_built_final_hook();
        if self.is_closed() {
            return Err(crate::error("views-unavailable", "the dataset is closing"));
        }
        last_info.ok_or(Error::Timeout)
    }
}

#[cfg(test)]
thread_local! {
    static WAIT_BUILT_FINAL_HOOK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct WaitBuiltFinalHookGuard;

#[cfg(test)]
impl Drop for WaitBuiltFinalHookGuard {
    fn drop(&mut self) {
        WAIT_BUILT_FINAL_HOOK.with(|h| *h.borrow_mut() = None);
    }
}

#[cfg(test)]
pub(crate) fn set_wait_built_final_hook(f: impl FnMut() + 'static) -> WaitBuiltFinalHookGuard {
    WAIT_BUILT_FINAL_HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    WaitBuiltFinalHookGuard
}

#[cfg(test)]
fn fire_wait_built_final_hook() {
    let f = WAIT_BUILT_FINAL_HOOK.with(|h| h.borrow_mut().take());
    if let Some(mut f) = f {
        f();
        WAIT_BUILT_FINAL_HOOK.with(|h| {
            if h.borrow().is_none() {
                *h.borrow_mut() = Some(f);
            }
        });
    }
}
