//! The incremental comparison of two states (spec F18 §5.2): the materialization that one
//! state still holds is updated to the other in a private overlay.
//!
//! The overlay shares the index of the first state and takes the changes of the input
//! graphs, and the reasoner's own maintenance then updates its inferred graph. What
//! changed there is the entailment diff. Neither the dataset, its kept closure nor its
//! record is written.

use super::*;
use crate::reasoning::INFERRED_GRAPH;
use sparkles_reasoner::GraphRef;
use sparkles_reasoner::diagnostics::{
    DiagnoseOptions, DiagnosticControls, DiagnosticsReport, LiteralTypings, MAX_LIMIT,
};
use std::collections::BTreeSet;

/// The materialization that a state holds exactly as a run over the state would derive
/// it, by the commit that wrote it.
#[derive(Clone, Debug)]
pub(crate) struct Reusable {
    pub commit: u64,
    /// what the run reported about the state
    pub warnings: Vec<String>,
}

/// Whether the caller proved `record` fresh for `snapshot` and its stored inferences also
/// equal a new run of `program`. A program that creates blank nodes or reads the clock
/// gives other terms in each run, and a write to the inferred graph itself leaves a
/// record fresh. So does a graph that only a new run would read, such as the graph that an
/// import names once the run took the import from its mapped location.
pub(crate) fn reusable(
    dataset: &Dataset,
    snapshot: &Arc<Snapshot>,
    record: &crate::reasoning::ReasoningRecord,
    program: &AnalysisProgram,
    options: &AnalysisOptions,
    control: &AnalysisControl,
) -> Result<Option<Reusable>> {
    let Some(commit) = record.commit else {
        return Ok(None);
    };
    if record.storage.is_some() || snapshot.derived_layer().is_some() {
        return Ok(None);
    }
    let blocker = sparkles_reasoner::maintenance_blocker(
        &program.profile,
        &program.extras,
        snapshot,
        control.available(options, 0)?.map(|bytes| bytes / 8),
        dataset.pool().map(|pool| pool.work_parent()),
    )
    .map_err(|error| materialization_error(control, error))?;
    if blocker.is_some() {
        return Ok(None);
    }
    let store = dataset.store();
    let written = store.reasoning_inputs_changed_at(
        store.dataset_id(),
        commit,
        snapshot.commit,
        Some(snapshot),
        vec![INFERRED_GRAPH.to_string()],
        &|| control.check(),
    )?;
    if written != Some(false) {
        return Ok(None);
    }
    let (resolved, _) = input_graphs_controlled(
        snapshot,
        program,
        options,
        control,
        control.available(options, 0)?.map(|bytes| bytes / 8),
        dataset.pool().map(|pool| pool.work_parent()),
    )?;
    let read: Vec<_> = match &record.input_graphs {
        None => vec![crate::id::Id::DEFAULT_GRAPH],
        Some(names) => names
            .iter()
            .filter_map(|name| match name.as_str() {
                "default" => Some(crate::id::Id::DEFAULT_GRAPH),
                iri => snapshot.lookup_iri(iri),
            })
            .collect(),
    };
    // A graph without quads gives neither run anything.
    let held = |graphs: Vec<crate::id::Id>| -> Result<BTreeSet<crate::id::Id>> {
        let mut held = BTreeSet::new();
        for graph in graphs {
            control.check()?;
            if snapshot.count(crate::index::Perm::Gspo, &[graph.0])? > 0 {
                held.insert(graph);
            }
        }
        Ok(held)
    };
    Ok((held(resolved)? == held(read)?).then(|| Reusable {
        commit,
        warnings: record.warnings.clone(),
    }))
}

/// One comparison from a state whose materialization is [`Reusable`].
pub(crate) struct Change<'a> {
    /// the dataset whose prefixes and pool the request uses
    pub dataset: &'a Dataset,
    /// the dataset of the branch that holds `from`
    pub owner: &'a Dataset,
    pub from: &'a Arc<Snapshot>,
    pub reusable: &'a Reusable,
    pub to: &'a Arc<Snapshot>,
    pub program: &'a AnalysisProgram,
    pub options: &'a AnalysisOptions,
    pub control: &'a AnalysisControl,
}

/// The input graphs of a state: their ids, their sorted names, and the bytes both take.
type Graphs = (Vec<crate::id::Id>, Vec<GraphRef>, usize);

/// The two states of a comparison, holding only the inferred facts that one closure has
/// and the other lacks. `None` when the change cannot be maintained: the generalized
/// facts of the materialization are gone, the states read no or different graphs, or
/// the inferred graph is itself an input.
pub(crate) fn change(req: Change<'_>) -> Result<Option<(State, State)>> {
    let Change {
        dataset,
        owner,
        from,
        reusable,
        to,
        program,
        options,
        control,
    } = req;
    control.check()?;
    let available = control.available(options, 0)?;
    let share = available.map(|bytes| bytes / 8);
    let pool = dataset.state().pool.clone();
    let parent = pool.as_ref().map(|pool| pool.work_parent());
    let graphs = |snapshot: &Arc<Snapshot>| -> Result<Graphs> {
        let (ids, id_bytes) =
            input_graphs_controlled(snapshot, program, options, control, share, parent.clone())?;
        let (mut names, name_bytes) =
            graph_refs_controlled(snapshot, &ids, &[], share, parent.clone(), control)?;
        names.sort();
        names.dedup();
        Ok((ids, names, id_bytes + name_bytes))
    };
    let (from_ids, names, from_bytes) = graphs(from)?;
    let (to_ids, to_names, to_bytes) = graphs(to)?;
    let inferred = GraphRef::Named(INFERRED_GRAPH.to_string());
    if names.is_empty() || names != to_names || names.contains(&inferred) {
        return Ok(None);
    }
    let mut bytes = 0;
    let mut memory = Memory::new(None, parent.clone());
    hold_state(share, &mut bytes, &mut memory, from_bytes + to_bytes)?;

    let diagnostic_controls = |max_memory: Option<usize>| DiagnosticControls {
        deadline: control.deadline,
        cancel: Some(control.cancel.clone()),
        max_memory: max_memory.map(|bytes| bytes as u64),
        access: None,
        memory_parent: parent.clone(),
    };
    let closure = &owner.state().closure;
    let Some(typings) = sparkles_reasoner::literal_typings_controlled_guarded(
        owner.store(),
        reusable.commit,
        Some(closure),
        &diagnostic_controls(share),
    )
    .map_err(|error| materialization_error(control, error))?
    else {
        return Ok(None);
    };
    let (overlay, before) = owner
        .store()
        .overlay_change_with_parent(
            (from, &from_ids),
            (to, &to_ids),
            crate::store::StoreOptions {
                max_memory_bytes: share.map(|bytes| bytes as u64),
                result_cache_bytes: 0,
                service_cache_bytes: 0,
                union_default_graph: false,
                ..Default::default()
            },
            &control.write_options(),
            parent.clone(),
        )
        .map_err(|error| control.error(error))?;
    let Some(cache) = sparkles_reasoner::Cache::for_overlay(
        owner.store(),
        reusable.commit,
        Some(closure),
        (&program.profile, &program.extras),
        (before.clone(), names.clone()),
        (share, parent.clone()),
        &|| control.check().map_err(anyhow::Error::new),
    )
    .map_err(|error| materialization_error(control, error))?
    else {
        return Ok(None);
    };
    let ordinal =
        overlay.reserve_simulation_blank_range(control.witnesses.get().map(|map| map.ordinal()))?;
    let context = analysis_context(program, control, share, ordinal, parent.clone())?;
    let mut request = reason_options(options, control, names.clone(), share, parent.clone());
    request.analysis = Some(context.clone());
    let outcome = sparkles_reasoner::materialize_incremental(
        &overlay,
        &program.profile,
        &program.extras,
        sparkles_reasoner::Incremental {
            since: Some(before.commit),
            cache: Some(&cache),
        },
        &request,
    )
    .map_err(|error| materialization_error(control, error))?;
    control.check()?;
    drop(cache);
    // An update counts what it derives, and a full run what it holds. The limit is on the
    // materialization of the state, whichever way it was reached.
    if outcome.inferred > request.max_inferred as u64 {
        return Err(budget(format!(
            "the entailment analysis inferred more than {} triples",
            request.max_inferred
        )));
    }
    #[cfg(test)]
    observe(outcome.method, outcome.fallback.clone());
    let after = overlay.snapshot();
    let (mut removed, mut added) = (Facts::new(), Facts::new());
    if let Some(graph) = after.lookup_iri(INFERRED_GRAPH) {
        let mut failed = None;
        let mut seen = 0u64;
        before.delta.changes_since(&after.delta, |quad| {
            let step = (|| {
                seen += 1;
                if seen.is_multiple_of(1024) {
                    control.check()?;
                }
                if quad[3] != graph {
                    return Ok(());
                }
                let held = after.contains(quad)?;
                if held == before.contains(quad)? {
                    return Ok(());
                }
                // A fact that either state asserts is in its closure, and an assertion is
                // not itself a consequence.
                for &input in &from_ids {
                    let asserted = [quad[0], quad[1], quad[2], input];
                    if before.contains(&asserted)? || after.contains(&asserted)? {
                        return Ok(());
                    }
                }
                let mut scratch = Memory::new(share.map(|n| n as u64), parent.clone());
                let triple = decode_fact(&after, quad, control, &mut scratch)?;
                let key = fact_key(&triple);
                hold_state(share, &mut bytes, &mut memory, fact_bytes(&key, &triple))?;
                let facts = if held { &mut added } else { &mut removed };
                facts.insert(key, triple);
                Ok(())
            })();
            failed = step.err();
            failed.is_none()
        });
        if let Some(error) = failed {
            return Err(control.error(error));
        }
    }
    let after_typings = context
        .take_literal_typings_guarded(after.commit)
        .ok_or_else(|| budget("the analysis did not retain its generalized diagnostics"))?;
    let graph_names: Vec<String> = names.iter().map(|g| g.as_str().to_string()).collect();
    let prefixes: Vec<_> = dataset.store().prefixes().into_iter().collect();
    let diagnose = |snapshot: &Arc<Snapshot>, typings: &LiteralTypings, bytes: &mut usize| {
        let (report, guard) = sparkles_reasoner::diagnostics::diagnose_controlled_guarded(
            snapshot.clone(),
            &DiagnoseOptions {
                inferences: true,
                graphs: graph_names.clone(),
                limit: MAX_LIMIT,
                timeout: control.remaining(),
                prefixes: prefixes.clone(),
                grant: pool.as_ref().map(|pool| Arc::new(pool.empty_grant())),
                ..Default::default()
            },
            Some(typings),
            &diagnostic_controls(available.map(|bytes| bytes / 16)),
        )
        .map_err(|error| diagnostic_error(control, error))?;
        for finding in &report.findings {
            hold(share, bytes, diagnostic_bytes(finding))?;
        }
        Ok::<(DiagnosticsReport, _), Error>((report, guard))
    };
    let (from_report, from_guard) = diagnose(&before, &typings, &mut bytes)?;
    let (to_report, to_guard) = diagnose(&after, &after_typings, &mut bytes)?;
    control.check()?;
    let state = |closure, diagnostics, guard, warnings, bytes, memory| State {
        asserted: Facts::new(),
        closure,
        diagnostics,
        bytes,
        warnings,
        _memory: memory,
        _diagnostics_memory: guard,
    };
    // One account covers both states. The caller adds their sizes.
    let empty = Memory::new(None, parent);
    Ok(Some((
        state(
            removed,
            from_report,
            from_guard,
            reusable.warnings.clone(),
            0,
            empty,
        ),
        state(added, to_report, to_guard, outcome.warnings, bytes, memory),
    )))
}

#[cfg(test)]
thread_local! {
    static OBSERVED: std::cell::RefCell<Vec<(sparkles_reasoner::Method, Option<String>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn observe(method: sparkles_reasoner::Method, fallback: Option<String>) {
    OBSERVED.with(|seen| seen.borrow_mut().push((method, fallback)));
}

/// How the overlays of this thread were maintained since the last call.
#[cfg(test)]
pub(crate) fn take_observed() -> Vec<(sparkles_reasoner::Method, Option<String>)> {
    OBSERVED.with(|seen| std::mem::take(&mut *seen.borrow_mut()))
}
