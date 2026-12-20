<script lang="ts">
  import { untrack } from 'svelte';
  import GraphView, { type GNode } from '$components/GraphView.svelte';
  import * as api from '$lib/api';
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
  const edges = $derived(
    incident.slice(offset, offset + 40).map((e, i) => ({
      id: 'edge' + i,
      source: e.source,
      target: e.target,
      label: [e.inverse ? 'inverse' : '', e.property ? name(e.property) : '', e.kind, e.count]
        .filter((x) => x != null && x !== '')
        .join(' '),
    })),
  );
  const ids = $derived(
    [...new Set([focus, ...edges.flatMap((e) => [e.source, e.target])])].filter(Boolean),
  );
  let counts = $state.raw(new Map<string, number>());
  let problem = $state('');
  $effect(() => {
    if (!ids.length) return;
    const ctl = new AbortController();
    counts = new Map();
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
        counts = new Map(p.classes.map((c) => [c.class, c.instances]));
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
      label: name(id) + (counts.has(id) ? ' · ' + counts.get(id) + ' instances' : ''),
    })),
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
  <div class="canvas">
    <GraphView
      {nodes}
      {edges}
      onselect={(id) => {
        if (id) choose(id);
      }}
    />
  </div>
  {#if incident.length > 40}<div>
      <button class="btn" disabled={!offset} onclick={() => (offset -= 40)}>Previous</button>
      {offset + 1}–{offset + edges.length} of {incident.length}
      <button class="btn" disabled={offset + 40 >= incident.length} onclick={() => (offset += 40)}
        >Next</button
      >
    </div>{/if}
  <details>
    <summary>Entities and observed counts</summary>{#each nodes as n (n.id)}<p>
        {n.id} · {n.label}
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
