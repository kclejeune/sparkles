<script lang="ts">
  import { untrack } from 'svelte';
  import GraphView, { type GNode } from '$components/GraphView.svelte';
  import ClassChecks from '$components/ClassChecks.svelte';
  import * as api from '$lib/api';
  import { fmtInt } from '$lib/format';
  import {
    checkBadges,
    classChecks,
    edgeNote,
    guardConstraints,
    resultBadges,
    resultsByClass,
    type ClassResults,
  } from '$lib/schema-overlay';
  import { fromShacl } from '$lib/validation-overlay';
  import type { Diagram } from './review';
  let {
    diagram,
    graph,
    target,
    selected,
    name,
  }: {
    diagram: Diagram;
    graph: string | null;
    target: string;
    selected: string | null;
    name: (iri: string) => string;
  } = $props();
  let focus = $state(
    untrack(
      () => diagram.nodes.find((n) => n.iri === selected)?.iri ?? diagram.nodes[0]?.iri ?? '',
    ),
  );
  let filter = $state('');
  const matches = $derived(
    diagram.nodes.filter((n) => n.iri.toLowerCase().includes(filter.trim().toLowerCase())),
  );
  const incident = $derived(diagram.edges.filter((e) => e.source === focus || e.target === focus));
  let offset = $state(0);

  // --- the validation overlay ----------------------------------------------------------
  let overlay = $state<'declared' | 'results' | 'none'>('declared');
  let profiles = $state.raw(new Map<string, api.ClassProfile>());
  let layer = $state.raw<api.ConstraintsLayer | null>(null);
  let layerProblem = $state('');
  let report = $state.raw<ClassResults | null>(null);
  let reportProblem = $state('');
  let validating = $state(false);
  const at = $derived('commit:' + diagram.commit);
  $effect(() => {
    const [ds, state] = [target, at];
    const ctl = new AbortController();
    layer = null;
    layerProblem = '';
    guardConstraints(ds, { at: state, signal: ctl.signal }).then(
      (l) => {
        if (!ctl.signal.aborted) layer = l;
      },
      (e) => {
        if (!ctl.signal.aborted) layerProblem = api.errorMessage(e);
      },
    );
    return () => ctl.abort();
  });
  // a report covers the whole dataset, so it is read only when it is asked for
  $effect(() => {
    const [ds, commit, state] = [target, diagram.commit, at];
    if (overlay !== 'results') return;
    const ctl = new AbortController();
    report = null;
    reportProblem = '';
    validating = true;
    api
      .guardReportAt(ds, commit, ctl.signal)
      .then((r) =>
        resultsByClass(r.results.map(fromShacl), (query) =>
          api.select(ds, query, { at: state, signal: ctl.signal }),
        ),
      )
      .then(
        (r) => {
          if (!ctl.signal.aborted) report = r;
        },
        (e) => {
          if (!ctl.signal.aborted) reportProblem = api.errorMessage(e);
        },
      )
      .finally(() => {
        if (!ctl.signal.aborted) validating = false;
      });
    return () => ctl.abort();
  });
  const checks = $derived(layer ? classChecks(layer, profiles, name) : null);
  const marks = $derived(
    overlay === 'declared' && checks
      ? checkBadges(checks)
      : overlay === 'results' && report
        ? resultBadges(report)
        : null,
  );
  const declares = $derived(!!layer?.sources.length);

  /** The relationships drawn. The profiles follow these and not the labels made from them. */
  const drawn = $derived(incident.slice(offset, offset + 40));
  const edges = $derived(
    drawn.map((e, i) => ({
      id: 'edge' + i,
      source: e.source,
      target: e.target,
      label: [
        e.inverse ? 'inverse' : '',
        e.property ? name(e.property) : '',
        e.kind,
        e.count,
        overlay === 'declared' && !e.inverse ? edgeNote(checks?.get(e.source), e.property) : '',
      ]
        .filter((x) => x != null && x !== '')
        .join(' '),
    })),
  );
  const ids = $derived(
    [...new Set([focus, ...drawn.flatMap((e) => [e.source, e.target])])].filter(Boolean),
  );
  let problem = $state('');
  $effect(() => {
    if (!ids.length) return;
    const ctl = new AbortController();
    profiles = new Map();
    problem = '';
    api
      .schemaProfiles(target, {
        graph: graph ?? 'default',
        at: 'commit:' + diagram.commit,
        classes: ids,
        reasoning: false,
        signal: ctl.signal,
      })
      .then((p) => {
        if (ctl.signal.aborted) return;
        if (p.snapshot.commit !== diagram.commit)
          throw new Error('Observed profiles did not confirm the diagram revision.');
        profiles = new Map(p.classes.map((c) => [c.class, c]));
      })
      .catch((e) => {
        if (!ctl.signal.aborted) problem = api.errorMessage(e);
      });
    return () => ctl.abort();
  });
  const nodes = $derived<GNode[]>(
    ids.map((id) => ({
      id,
      kind: 'iri',
      title: id,
      focus: id === focus,
      label:
        name(id) + (profiles.has(id) ? ' · ' + profiles.get(id)!.instances + ' instances' : ''),
    })),
  );
  const visible = $derived(
    new Map(ids.flatMap((id) => (marks?.has(id) ? [[id, marks.get(id)!]] : []))),
  );
  function choose(iri: string) {
    focus = iri;
    offset = 0;
  }
</script>

<h2>Schema diagram</h2>
<p>
  Commit {diagram.commit} · {diagram.nodes.length} entities · {diagram.edges.length} relationships. Select
  a node to see its neighbours.
</p>
{#if diagram.truncated}<p class="warn-text">The server truncated this diagram.</p>{/if}
{#if problem}<p role="status">Observed counts unavailable. {problem}</p>{/if}
{#if diagram.nodes.length}
  <label>Find an IRI<input class="input" type="search" bind:value={filter} /></label>
  <label
    >Focal entity<select
      class="select"
      value={focus}
      onchange={(e) => choose(e.currentTarget.value)}
    >
      {#if !matches.slice(0, 200).some((n) => n.iri === focus)}<option value={focus}>{focus}</option
        >{/if}
      {#each matches.slice(0, 200) as node (node.iri)}<option value={node.iri}
          >{node.iri} · {node.kinds.join(', ')}</option
        >{/each}
    </select></label
  >
  {#if matches.length > 200}<small>Showing the first 200 matches. Refine the IRI to see more.</small
    >{/if}
  <label
    >Validation overlay<select class="select" bind:value={overlay}>
      <option value="declared">Declared constraints</option>
      <option value="results">Validation results</option>
      <option value="none">None</option>
    </select></label
  >
  {#if overlay === 'declared'}
    {#if layerProblem}<p role="status">Declared constraints unavailable. {layerProblem}</p>
    {:else if layer && !declares}<p class="faint">
        The dataset has no write-time shapes, so there are no constraints to show.
      </p>{:else if declares}<p class="faint">
        A badge marks a class with constraints in the write-time shapes. The comparison uses the
        direct instances in this graph and the shapes as they are now, and is not a validation.
      </p>{/if}
  {:else if overlay === 'results'}
    {#if validating}<p role="status">
        <span class="spinner"></span> Validating commit {diagram.commit} against the write-time shapes…
      </p>
    {:else if reportProblem}<p role="status">Validation results unavailable. {reportProblem}</p>
    {:else if report}<p role="status">
        Commit {diagram.commit} has {fmtInt(report.total)}
        {report.total === 1 ? 'result' : 'results'} against the write-time shapes as they are now. Each
        counts for every class of its focus node.
        {#if report.unplaced}{fmtInt(report.unplaced)} have a focus node that is blank or has no class.{/if}
        {#if report.skipped}{fmtInt(report.skipped)} more were not assigned to classes.{/if}
      </p>{/if}
  {/if}
  <div class="canvas">
    <GraphView
      {nodes}
      {edges}
      validation={visible.size ? { badges: visible, onbadge: choose } : null}
      onselect={(id) => {
        if (id) choose(id);
      }}
    />
  </div>
  {#if overlay === 'declared' && declares}
    <ClassChecks cls={name(focus)} {name} checks={checks?.get(focus) ?? []} />
  {:else if overlay === 'results' && report}
    <ClassChecks cls={name(focus)} {name} results={report.byClass.get(focus) ?? []} />
  {/if}
  {#if incident.length > 40}<div>
      <button class="btn" disabled={!offset} onclick={() => (offset -= 40)}>Previous</button>
      {offset + 1}–{offset + edges.length} of {incident.length}
      <button class="btn" disabled={offset + 40 >= incident.length} onclick={() => (offset += 40)}
        >Next</button
      >
    </div>{/if}
  <details>
    <summary>Entities and observed counts</summary>{#each nodes as n (n.id)}<p>
        {n.id} · {n.label}{marks?.has(n.id) ? ` · ${marks.get(n.id)!.words}` : ''}
      </p>{/each}
  </details>
{:else}<p>No declared entities in this graph.</p>{/if}

<style>
  .canvas {
    height: 440px;
    position: relative;
  }
  select {
    max-width: 100%;
  }
</style>
