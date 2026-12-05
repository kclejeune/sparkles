<script lang="ts">
  // Shared context bar for the Workbench editors: Graph selector, Branch selector, and
  // route-specific controls between or after them.
  import type { Snippet } from 'svelte';
  import type * as api from '$lib/api';
  import { MAIN } from '$lib/branches';
  import { iriName } from '$lib/ontology';
  import type { PrefixMap } from '$lib/rdf';

  let {
    graph,
    graphs,
    branch,
    branches,
    prefixes,
    ongraph,
    onbranch,
    afterGraph,
    afterBranch,
  }: {
    graph: string | null;
    graphs: readonly string[];
    branch: string | null;
    branches: readonly api.Branch[];
    prefixes: PrefixMap;
    ongraph: (graph: string | null) => void;
    onbranch: (branch: string | null) => void;
    afterGraph?: Snippet;
    afterBranch?: Snippet;
  } = $props();
</script>

<div class="page-context">
  <label class="form-row">
    Graph
    <select
      class="select"
      value={graph ?? ''}
      onchange={(e) => ongraph(e.currentTarget.value || null)}
    >
      <option value="">default graph</option>
      {#each graphs as g (g)}<option value={g}>{iriName(g, prefixes)}</option>{/each}
      {#if graph && !graphs.includes(graph)}<option value={graph}>{graph}</option>{/if}
    </select>
  </label>
  {@render afterGraph?.()}
  {#if branches.length}
    <label class="form-row">
      Branch
      <select
        class="select"
        value={branch ?? MAIN}
        onchange={(e) => onbranch(e.currentTarget.value === MAIN ? null : e.currentTarget.value)}
      >
        {#each branches as b (b.name)}<option value={b.name}
            >{b.name}{b.protected ? ' (protected)' : ''}</option
          >{/each}
      </select>
    </label>
  {/if}
  {@render afterBranch?.()}
</div>
