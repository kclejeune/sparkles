<script lang="ts">
  // The diagram of a set of SHACL or ShEx shapes (lib/shape-diagram.ts, lib/shexc.ts) with a
  // list of the same nodes. Validation results of the shapes show as badges.
  import { fmtInt } from '$lib/format';
  import { around, type ShapeDiagram, type ShapeEdge } from '$lib/shape-diagram';
  import type { Badge } from '$lib/validation-overlay';
  import GraphView, { type GNode } from './GraphView.svelte';

  let {
    diagram,
    selected = null,
    badges = null,
    unplaced = 0,
    onselect,
  }: {
    diagram: ShapeDiagram;
    selected?: string | null;
    /** Validation results by node id. */
    badges?: ReadonlyMap<string, Badge> | null;
    /** Results on shapes that the diagram cannot name. */
    unplaced?: number;
    /** A node was chosen in the drawing or in the list. */
    onselect?: (id: string) => void;
  } = $props();

  const KIND = { shape: 'iri', property: 'bnode', value: 'literal' } as const;
  const WORD = { shape: 'shape', property: 'property constraint', value: 'class or reference' };
  const shown = $derived(around(diagram, selected));
  const nodes = $derived<GNode[]>(
    shown.nodes.map((n) => ({
      id: n.id,
      label: n.label,
      kind: KIND[n.kind],
      title: [WORD[n.kind], ...n.constraints].join('\n'),
      focus: n.id === selected,
    })),
  );
  const labels = $derived(new Map(diagram.nodes.map((n) => [n.id, n.label])));
  const outgoing = $derived.by(() => {
    const m = new Map<string, ShapeEdge[]>();
    for (const e of diagram.edges) {
      const l = m.get(e.source);
      if (l) l.push(e);
      else m.set(e.source, [e]);
    }
    return m;
  });
  const drawn = $derived(new Set(shown.nodes.map((n) => n.id)));
  const visible = $derived(new Map([...(badges ?? [])].filter(([id]) => drawn.has(id))));
</script>

{#if diagram.nodes.length}
  <div class="canvas">
    <GraphView
      {nodes}
      edges={shown.edges}
      {selected}
      onselect={(id) => id && onselect?.(id)}
      validation={visible.size ? { badges: visible, onbadge: (id) => onselect?.(id) } : null}
    />
  </div>
  {#if shown.omitted}
    <p class="muted" data-testid="omitted">
      The drawing shows the {fmtInt(shown.nodes.length)} nodes nearest to the selected one and leaves
      out {fmtInt(shown.omitted)}. The list has all of them.
    </p>
  {/if}
  {#if unplaced}
    <p class="muted" data-testid="unplaced">
      {fmtInt(unplaced)}
      {unplaced === 1 ? 'result comes' : 'results come'} from shapes without an IRI, which the diagram
      cannot mark.
    </p>
  {/if}
  <details class="disclosure">
    <summary>Shapes and constraints as a list</summary>
    <ul>
      {#each diagram.nodes as n (n.id)}
        <li>
          {#if onselect}
            <button class="link" aria-pressed={n.id === selected} onclick={() => onselect(n.id)}
              >{n.label}</button
            >
          {:else}<strong>{n.label}</strong>{/if}
          <span class="faint">{WORD[n.kind]}</span>
          {#if badges?.has(n.id)}<span class="badge danger">{badges.get(n.id)?.words}</span>{/if}
          {#if n.constraints.length}<span>{n.constraints.join(' · ')}</span>{/if}
          {#each outgoing.get(n.id) ?? [] as e (e.id)}
            <span class="faint">{e.label} → {labels.get(e.target) ?? e.target}</span>
          {/each}
        </li>
      {/each}
    </ul>
  </details>
{:else}
  <p class="muted">There are no shapes to draw.</p>
{/if}

<style>
  .canvas {
    position: relative;
    height: 440px;
  }
  ul {
    display: grid;
    gap: var(--sp-1);
    max-height: 320px;
    margin: var(--sp-2) 0 0;
    padding: 0;
    overflow: auto;
    list-style: none;
  }
  li {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-1) var(--sp-2);
  }
  button.link {
    padding: 0;
    border: 0;
    background: none;
    color: var(--iri);
    font: inherit;
    text-align: left;
    white-space: pre-line;
    cursor: pointer;
  }
</style>
