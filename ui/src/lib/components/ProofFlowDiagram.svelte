<script lang="ts">
  // Zero-dependency interactive SVG Proof Flow / DAG component.
  // Renders derivations (--why / --why-not) and EL/DL minimal justifications using only
  // Sparkles' CSS design tokens, with ancestor+descendant path highlighting, keyboard
  // navigation, syntax switching support, and one-click Mermaid export.
  import { onDestroy } from 'svelte';
  import type { PrefixMap } from '$lib/rdf';
  import type { ProofSyntax } from '$lib/proof-text';
  import type { Derivation } from '$lib/why';
  import {
    buildDerivationFlow,
    buildJustificationFlow,
    computeActivePath,
    fitFlowGraph,
    flowToMermaid,
    type DerivationFlowOptions,
    type JustificationFlowInput,
    type PositionedNode,
  } from '$lib/proof-flow';
  import Icon from './Icon.svelte';

  let {
    tree,
    justification,
    syntax,
    prefixes,
    missing = 'missing',
    flowOptions,
    onopen,
  }: {
    tree?: Derivation;
    justification?: JustificationFlowInput;
    syntax: ProofSyntax;
    prefixes: PrefixMap;
    missing?: string;
    flowOptions?: DerivationFlowOptions;
    onopen?: (iri: string) => void;
  } = $props();

  /** A wide proof shrinks to this scale to fit its box, and scrolls in it beyond that. */
  const MIN_SCALE = 0.6;

  const uid = $props.id();
  const arrowId = `flow-arrow-${uid}`;
  const arrowActiveId = `flow-arrow-active-${uid}`;
  const arrowMissingId = `flow-arrow-missing-${uid}`;
  const descId = `flow-desc-${uid}`;

  const graph = $derived(
    justification
      ? buildJustificationFlow(justification, syntax, prefixes)
      : tree
        ? buildDerivationFlow(tree, syntax, prefixes, { missingLabel: missing, ...flowOptions })
        : { nodes: [], edges: [], summary: 'Empty proof flow.' },
  );
  /** The width the picture has, inside the canvas's padding. 0 until it is measured. */
  let room = $state(0);
  const layout = $derived(fitFlowGraph(graph, room));
  const mermaid = $derived(flowToMermaid(graph));

  let hoveredId = $state<string | null>(null);
  let focusedId = $state<string | null>(null);
  let pinnedId = $state<string | null>(null);
  let copyState = $state<'idle' | 'copied' | 'failed'>('idle');
  let copyAnnouncement = $state('');
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  let copyGen = 0;

  function clearCopyTimer() {
    if (copyTimer !== null) {
      clearTimeout(copyTimer);
      copyTimer = null;
    }
  }

  function invalidateCopy() {
    copyGen += 1;
    clearCopyTimer();
  }

  onDestroy(invalidateCopy);

  $effect(() => {
    void graph;
    hoveredId = null;
    focusedId = null;
    pinnedId = null;
    invalidateCopy();
    copyState = 'idle';
    copyAnnouncement = '';
  });

  const activeId = $derived(hoveredId ?? focusedId ?? pinnedId);
  const activePath = $derived(computeActivePath(graph, activeId));
  const hasActive = $derived(activeId !== null && activePath.nodes.size > 0);
  const activeNode = $derived(
    activeId ? (layout.nodes.find((n) => n.id === activeId) ?? null) : null,
  );

  function togglePin(node: PositionedNode) {
    pinnedId = pinnedId === node.id ? null : node.id;
  }

  function onNodeKeydown(e: KeyboardEvent, node: PositionedNode) {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      togglePin(node);
    } else if (e.key === 'Escape' && pinnedId) {
      e.preventDefault();
      pinnedId = null;
    }
  }

  async function copyMermaid() {
    invalidateCopy();
    const gen = copyGen;
    const writeText =
      typeof navigator !== 'undefined' && typeof navigator.clipboard?.writeText === 'function'
        ? navigator.clipboard.writeText.bind(navigator.clipboard)
        : null;
    if (!writeText) {
      copyState = 'failed';
      copyAnnouncement = 'Copy failed: clipboard is unavailable.';
      copyTimer = setTimeout(() => {
        if (gen !== copyGen) return;
        copyState = 'idle';
        copyAnnouncement = '';
        copyTimer = null;
      }, 2400);
      return;
    }
    try {
      await writeText(mermaid);
      if (gen !== copyGen) return;
      copyState = 'copied';
      copyAnnouncement = 'Copied Mermaid diagram to clipboard.';
      copyTimer = setTimeout(() => {
        if (gen !== copyGen) return;
        copyState = 'idle';
        copyAnnouncement = '';
        copyTimer = null;
      }, 1800);
    } catch {
      if (gen !== copyGen) return;
      copyState = 'failed';
      copyAnnouncement = 'Copy failed: could not write to clipboard.';
      copyTimer = setTimeout(() => {
        if (gen !== copyGen) return;
        copyState = 'idle';
        copyAnnouncement = '';
        copyTimer = null;
      }, 2400);
    }
  }
</script>

<div class="flow-wrap" data-testid="proof-flow" data-syntax={syntax} data-mermaid={mermaid}>
  <div class="flow-toolbar">
    <span class="flow-hint" aria-live="polite">
      {#if activeNode}
        <strong>{activeNode.badge}</strong>: {activeNode.label}
        {#if activeNode.iri && onopen}
          <button
            type="button"
            class="btn xs ghost"
            onclick={() => activeNode.iri && onopen(activeNode.iri)}>Open resource</button
          >
        {/if}
      {:else}
        Hover or focus any node to highlight its inference path.
      {/if}
    </span>
    <button
      type="button"
      class="btn xs ghost"
      data-testid="copy-mermaid"
      data-copy-state={copyState}
      aria-label="Copy Mermaid diagram"
      onclick={() => void copyMermaid()}
    >
      <Icon
        name={copyState === 'copied' ? 'check' : copyState === 'failed' ? 'alert' : 'copy'}
        size={12}
      />
      {copyState === 'copied'
        ? 'Copied Mermaid'
        : copyState === 'failed'
          ? 'Copy failed'
          : 'Copy Mermaid'}
    </button>
    <span class="sr-only" role="status" aria-live="polite" data-testid="copy-status"
      >{copyAnnouncement}</span
    >
  </div>

  <div class="flow-canvas">
    <div class="flow-room" bind:clientWidth={room}></div>
    <svg
      class="flow-svg"
      style:min-width={`${Math.round(layout.width * MIN_SCALE)}px`}
      viewBox={`0 0 ${layout.width} ${layout.height}`}
      width={layout.width}
      height={layout.height}
      role="group"
      aria-label={graph.summary}
      aria-describedby={descId}
    >
      <title>{graph.summary}</title>
      <desc id={descId}
        >Interactive proof flow diagram. Focus any node and press Enter or Space to pin its
        inference path.</desc
      >
      <defs>
        <marker
          id={arrowId}
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="6"
          markerHeight="6"
          orient="auto-start-reverse"
        >
          <path d="M 0 1 L 10 5 L 0 9 z" class="arrow-head" />
        </marker>
        <marker
          id={arrowActiveId}
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="6"
          markerHeight="6"
          orient="auto-start-reverse"
        >
          <path d="M 0 1 L 10 5 L 0 9 z" class="arrow-head active" />
        </marker>
        <marker
          id={arrowMissingId}
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="6"
          markerHeight="6"
          orient="auto-start-reverse"
        >
          <path d="M 0 1 L 10 5 L 0 9 z" class="arrow-head missing" />
        </marker>
      </defs>

      <g class="edges">
        {#each layout.edges as edge (edge.id)}
          {@const onPath = activePath.edges.has(edge.id)}
          {@const dimmed = hasActive && !onPath}
          <path
            class="flow-edge"
            class:dashed={edge.dashed}
            class:active={onPath}
            class:dimmed
            data-edge-from={edge.from}
            data-edge-to={edge.to}
            d={edge.path}
            marker-end={`url(#${onPath ? arrowActiveId : edge.dashed ? arrowMissingId : arrowId})`}
          />
        {/each}
      </g>

      <g class="nodes">
        {#each layout.nodes as node (node.id)}
          {@const onPath = activePath.nodes.has(node.id)}
          {@const dimmed = hasActive && !onPath}
          {@const isPinned = pinnedId === node.id}
          <g
            class="flow-node kind-{node.kind}"
            class:dashed={node.dashed}
            class:active={onPath}
            class:pinned={isPinned}
            class:dimmed
            data-node-id={node.id}
            data-node-kind={node.kind}
            transform={`translate(${node.x}, ${node.y})`}
            tabindex="0"
            role="button"
            aria-pressed={isPinned}
            aria-label={`${node.badge}: ${node.label}`}
            onmouseenter={() => (hoveredId = node.id)}
            onmouseleave={() => {
              if (hoveredId === node.id) hoveredId = null;
            }}
            onfocus={() => (focusedId = node.id)}
            onblur={() => {
              if (focusedId === node.id) focusedId = null;
            }}
            onclick={() => togglePin(node)}
            onkeydown={(e) => onNodeKeydown(e, node)}
          >
            <title>{node.title}</title>
            <rect
              class="node-box"
              width={node.width}
              height={node.height}
              rx={node.pill ? Math.round(node.height / 2) : 8}
              ry={node.pill ? Math.round(node.height / 2) : 8}
            />
            <text class="node-badge" x={node.width / 2} y={15} text-anchor="middle">
              {node.badgeText}
            </text>
            {#each node.lines as line, li (li)}
              <text
                class="node-label"
                class:mono={syntax !== 'plain' && !node.pill}
                x={node.width / 2}
                y={32 + li * 15}
                text-anchor="middle"
              >
                {line}
              </text>
            {/each}
          </g>
        {/each}
      </g>
    </svg>
  </div>
  <p class="sr-only" data-testid="flow-summary">{graph.summary}</p>
</div>

<style>
  .flow-wrap {
    display: grid;
    gap: var(--sp-2);
    width: 100%;
    min-width: 0;
  }
  .flow-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
    font-size: var(--fs-xs);
    color: var(--text-2);
  }
  .flow-toolbar > .btn {
    flex: none;
  }
  /* the hint wraps beside the button before the button goes to a line of its own */
  .flow-hint {
    flex: 1 1 160px;
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-1);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .flow-canvas {
    width: 100%;
    overflow-x: auto;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
    padding: var(--sp-2);
  }
  .flow-svg {
    display: block;
    margin: 0 auto;
    max-width: 100%;
    height: auto;
    font-family: var(--font-ui);
  }
  .flow-edge {
    fill: none;
    stroke: var(--border-strong);
    stroke-width: 1.5;
    transition:
      opacity 0.14s ease,
      stroke 0.14s ease,
      stroke-width 0.14s ease;
  }
  .flow-edge.dashed {
    stroke: var(--warn);
    stroke-dasharray: 5 4;
  }
  .flow-edge.active {
    stroke: var(--iri);
    stroke-width: 2.25;
  }
  .flow-edge.dashed.active {
    stroke: var(--warn);
    stroke-width: 2.25;
  }
  .flow-edge.dimmed {
    opacity: 0.24;
  }
  .arrow-head {
    fill: var(--border-strong);
  }
  .arrow-head.active {
    fill: var(--iri);
  }
  .arrow-head.missing {
    fill: var(--warn);
  }
  .flow-node {
    cursor: pointer;
    outline: none;
    transition: opacity 0.14s ease;
  }
  .flow-node.dimmed {
    opacity: 0.28;
  }
  .node-box {
    fill: var(--surface);
    stroke: var(--border-strong);
    stroke-width: 1.25;
    transition:
      stroke 0.14s ease,
      stroke-width 0.14s ease;
  }
  .flow-node.dashed .node-box {
    stroke-dasharray: 5 4;
  }
  .kind-asserted .node-box {
    fill: var(--ok-soft);
    stroke: var(--ok);
  }
  .kind-conclusion .node-box {
    fill: var(--ok-soft);
    stroke: var(--ok);
    stroke-width: 2;
  }
  .kind-hypothetical .node-box {
    fill: var(--warn-soft);
    stroke: var(--warn);
    stroke-width: 2;
  }
  .kind-missing .node-box,
  .kind-warning .node-box {
    fill: var(--warn-soft);
    stroke: var(--warn);
    stroke-width: 1.75;
  }
  .kind-shared .node-box {
    fill: var(--surface);
    stroke: var(--border-strong);
  }
  .kind-rule .node-box {
    fill: var(--inferred-soft);
    stroke: var(--inferred);
  }
  .kind-builtin .node-box {
    fill: var(--warn-soft);
    stroke: var(--warn);
  }
  .kind-axiom .node-box {
    fill: var(--surface);
    stroke: var(--iri);
  }
  .kind-tbox .node-box {
    fill: var(--inferred-soft);
    stroke: var(--bnode);
  }
  .kind-abox .node-box {
    fill: var(--ok-soft);
    stroke: var(--iri);
  }
  .kind-finding .node-box {
    fill: var(--danger-soft);
    stroke: var(--danger);
    stroke-width: 2;
  }
  .flow-node.active .node-box,
  .flow-node:hover .node-box {
    stroke-width: 2.25;
  }
  .flow-node:focus-visible .node-box {
    stroke: var(--focus-ring);
    stroke-width: 2.5;
  }
  .node-badge {
    fill: var(--text-2);
    font-size: var(--fs-xs);
    font-weight: 600;
  }
  .kind-missing .node-badge,
  .kind-hypothetical .node-badge,
  .kind-warning .node-badge {
    fill: var(--warn);
  }
  .kind-asserted .node-badge,
  .kind-conclusion .node-badge {
    fill: var(--ok);
  }
  .kind-rule .node-badge {
    fill: var(--inferred);
  }
  .kind-tbox .node-badge {
    fill: var(--bnode);
  }
  .kind-abox .node-badge {
    fill: var(--iri);
  }
  .kind-finding .node-badge {
    fill: var(--danger);
  }
  .node-label {
    fill: var(--text);
    font-size: var(--fs-xs);
    font-weight: 500;
  }
  .node-label.mono {
    font-family: var(--font-mono);
  }
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
    white-space: nowrap;
  }
  @media (prefers-reduced-motion: reduce) {
    .flow-edge,
    .flow-node,
    .node-box {
      transition: none;
    }
  }
</style>
