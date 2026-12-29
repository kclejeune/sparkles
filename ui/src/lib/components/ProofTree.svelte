<script lang="ts">
  // An inference as one line in words and a tree of its causes. Every derived fact names its
  // rule in a badge, and an asserted fact opens to the exact statement and its graph.
  import { displayIri, toSparql, type PrefixMap } from '$lib/rdf';
  import { iriForm } from '$lib/iri-form.svelte';
  import { proofNamer, proofSummary, statement, type ProofSyntax } from '$lib/proof-text';
  import type { DerivationFlowOptions } from '$lib/proof-flow';
  import { ruleGloss, type Derivation, type RelationAtom } from '$lib/why';
  import ProofFact from './ProofFact.svelte';
  import ProofFlowDiagram from './ProofFlowDiagram.svelte';
  import SyntaxToggle from './SyntaxToggle.svelte';

  let {
    tree,
    prefixes,
    onopen,
    onexpand,
    expanding,
    missing = 'missing',
    flowOptions,
    root = false,
    chosen = $bindable(null),
    view = $bindable('tree'),
  }: {
    tree: Derivation;
    prefixes: PrefixMap;
    onopen?: (iri: string) => void;
    /** Ask for the derivation of a fact that the answer cut. */
    onexpand?: (d: Derivation) => void;
    expanding?: ReadonlySet<number>;
    /** What a fact that is not in the data is called. */
    missing?: string;
    /** Optional metadata and cross-tree shared definitions for Flow view and Mermaid export. */
    flowOptions?: DerivationFlowOptions;
    /** Repeat the conclusion at the root, where nothing above the tree shows it. */
    root?: boolean;
    /** The syntax chosen for this proof. Until then it follows the page's Raw RDF switch. */
    chosen?: ProofSyntax | null;
    /** Whether to render the nested list (`tree`) or the interactive SVG DAG (`flow`). */
    view?: 'tree' | 'flow';
  } = $props();

  const syntax = $derived<ProofSyntax>(chosen ?? (iriForm.raw ? 'raw' : 'plain'));
  /** Nodes folded by the person, by id. */
  let folded = $state(new Set<number>());
  /** Asserted facts opened to their statement. A repeated fact has one id, so by path. */
  let opened = $state(new Set<string>());

  const name = $derived(proofNamer(tree, prefixes));
  const graphLabel = (g: string) => (g === 'default' ? 'default' : displayIri(g, prefixes));

  function flip<T>(set: Set<T>, key: T): Set<T> {
    const next = new Set(set);
    if (!next.delete(key)) next.add(key);
    return next;
  }
</script>

{#snippet atom(r: RelationAtom)}
  <span class="mono fact" data-relation={r.name}
    >{r.name}({r.args
      .map((a) =>
        a.type === 'uri' && syntax !== 'raw' ? displayIri(a.value, prefixes) : toSparql(a),
      )
      .join(', ')})</span
  >
{/snippet}

{#snippet how(d: Derivation, path: string)}
  {#if d.kind === 'asserted' && d.missing}
    <span class="how faint">{missing}</span>
  {:else if d.kind === 'asserted'}
    <button
      type="button"
      class="how leaf faint"
      aria-expanded={opened.has(path)}
      title="Show the asserted statement"
      onclick={() => (opened = flip(opened, path))}
      >{d.graph ? `asserted · graph ${graphLabel(d.graph)}` : 'asserted · RDFS schema'}</button
    >
  {:else if d.kind === 'unexplained'}
    <span class="how faint">not explained within the search budget</span>
  {:else if d.kind === 'ref'}
    <span class="how faint">derived deeper than shown</span>
  {:else}
    {@const gloss = d.rule ? ruleGloss(d.rule.name) : ''}
    {@const id = d.rule?.owl2rl && d.rule.owl2rl !== d.rule.name ? d.rule.owl2rl : ''}
    <span class="how faint"
      >{d.kind === 'axiom' ? 'axiom of' : 'derived by'}{' '}<span
        class="rule mono"
        title={d.rule ? `Rule of the ${d.rule.profile} profile` : undefined}
        >{d.rule?.name ?? 'a rule'}</span
      >{#if id}{' '}(OWL 2 RL {id}){/if}{gloss ? ` (${gloss})` : ''}{d.shared
        ? ' · as above'
        : ''}</span
    >
  {/if}
{/snippet}

{#snippet node(d: Derivation, top: boolean, path: string)}
  {@const kids = d.premises ?? []}
  {@const open = !folded.has(d.id)}
  <li class="node {d.kind}" data-kind={d.kind} data-rule={d.rule?.name ?? ''}>
    <div class="row">
      {#if kids.length}
        <button
          type="button"
          class="fold"
          aria-expanded={open}
          aria-label={open ? 'Fold premises' : 'Show premises'}
          onclick={() => (folded = flip(folded, d.id))}
          ><span class="caret" class:open>▸</span></button
        >
      {:else}
        <span class="fold-pad" aria-hidden="true"></span>
      {/if}
      {#if !top || root}
        {#if d.relation}{@render atom(d.relation)}{:else}<ProofFact
            triple={d.triple}
            {syntax}
            {name}
            {prefixes}
            {onopen}
          />{/if}
      {/if}
      {@render how(d, path)}
      {#if d.kind === 'ref' && onexpand}
        <button
          type="button"
          class="btn xs ghost"
          disabled={expanding?.has(d.id)}
          onclick={() => onexpand(d)}
        >
          {#if expanding?.has(d.id)}<span class="spinner"></span>{/if} Expand
        </button>
      {/if}
    </div>
    {#if opened.has(path)}
      <pre class="statement mono" aria-label="Asserted statement">{statement(
          d.triple,
          d.graph,
        )}</pre>
    {/if}
    {#if open && syntax === 'raw' && d.bindings && Object.keys(d.bindings).length}
      <div class="detail mono" aria-label="Rule bindings">
        {#each Object.entries(d.bindings) as [variable, term] (variable)}
          <div>?{variable} = {toSparql(term)}</div>
        {/each}
      </div>
    {/if}
    {#if open && d.builtins?.length}
      <ul class="detail" aria-label="Passed conditions">
        {#each d.builtins as b, i (i)}<li class="mono">{b.call} ✓</li>{/each}
      </ul>
    {/if}
    {#if d.generalized}<p class="detail faint">
        Intermediate rule fact. It is not stored as RDF.
      </p>{/if}
    {#if kids.length && open}
      <ul class="premises">
        {#each kids as k, i (k.id + ':' + i)}
          {@render node(k, false, `${path}.${i}`)}
        {/each}
      </ul>
    {/if}
  </li>
{/snippet}

<div class="proof">
  <p class="summary" data-testid="proof-summary">{proofSummary(tree, name, prefixes)}</p>
  <div class="controls">
    <SyntaxToggle bind:value={() => syntax, (s) => (chosen = s)} />
    <div class="segmented" aria-label="Proof view" data-testid="proof-view-toggle">
      <button type="button" aria-pressed={view === 'tree'} onclick={() => (view = 'tree')}
        >Tree</button
      >
      <button type="button" aria-pressed={view === 'flow'} onclick={() => (view = 'flow')}
        >Flow</button
      >
    </div>
  </div>
  {#if view === 'flow'}
    <ProofFlowDiagram {tree} {syntax} {prefixes} {missing} {flowOptions} {onopen} />
  {:else}
    <ul class="tree" aria-label="Derivation">
      {@render node(tree, true, `${tree.id}`)}
    </ul>
  {/if}
</div>

<style>
  .proof {
    display: grid;
    justify-items: start;
    gap: var(--sp-2);
    min-width: 0;
  }
  .summary {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .tree {
    width: 100%;
    min-width: 0;
  }
  .premises {
    margin-left: var(--sp-2);
    padding-left: var(--sp-3);
    border-left: 1px solid var(--border);
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--sp-half) var(--sp-2);
    padding: var(--sp-half) 0;
    font-size: var(--fs-sm);
  }
  .fact {
    overflow-wrap: anywhere;
  }
  .rule {
    padding: 0 var(--sp-1);
    border-radius: var(--r-sm);
    background: var(--surface-3);
    color: var(--text-2);
    font-size: var(--fs-xs);
  }
  .leaf {
    border: 0;
    border-radius: var(--r-sm);
    padding: 0;
    background: transparent;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .leaf:hover {
    color: var(--text);
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .leaf:focus-visible {
    box-shadow: var(--focus);
  }
  .statement {
    margin: 0 0 var(--sp-1) var(--sp-5);
    padding: var(--sp-2);
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
    font-size: var(--fs-xs);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .detail {
    margin: 0 0 var(--sp-1) var(--sp-5);
    font-size: var(--fs-xs);
    color: var(--text-2);
    overflow-wrap: anywhere;
  }
  .fold,
  .fold-pad {
    width: 18px;
    flex: 0 0 18px;
  }
  .fold {
    border: 0;
    background: transparent;
    padding: 0;
    cursor: pointer;
    color: var(--text-2);
  }
  .caret {
    display: inline-block;
    transition: transform 0.12s;
  }
  .caret.open {
    transform: rotate(90deg);
  }
  @media (prefers-reduced-motion: reduce) {
    .caret {
      transition: none;
    }
  }
</style>
