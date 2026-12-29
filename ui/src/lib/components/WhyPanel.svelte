<script lang="ts">
  // Why is this inferred? (docs/specs/U10-canvas-lenses.md §2.4): the derivation trees of
  // an inferred edge, with **Show on graph** to draw the premises, **Next** for another
  // derivation whose top rule differs, and the stale note of C08.
  import { onDestroy, untrack } from 'svelte';
  import { iriForm } from '$lib/iri-form.svelte';
  import { namer, proofNamer, type ProofSyntax } from '$lib/proof-text';
  import type { PrefixMap } from '$lib/rdf';
  import {
    explainsCommit,
    explainTriple,
    footer,
    deeper,
    graft,
    matchesPinnedMaterialization,
    maxId,
    sameRead,
    readFor,
    MAX_TREES,
    premiseTriples,
    staleNote,
    type Derivation,
    type MaterializationPin,
    type WhyContext,
    type WhyResult,
    type WhyTriple,
  } from '$lib/why';
  import Icon from './Icon.svelte';
  import ProofFact from './ProofFact.svelte';
  import ProofTree from './ProofTree.svelte';

  let {
    ds,
    triple,
    context,
    prefixes,
    past = false,
    pinnedMaterialization = null,
    atCommit,
    onshow,
    onopen,
    onclose,
    embedded = false,
  }: {
    /** The dataset, as `name@branch` on a branch. */
    ds: string;
    triple: WhyTriple;
    context?: WhyContext;
    prefixes: PrefixMap;
    /**
     * The canvas shows a past state. The route explains the current inferences only, so
     * the panel says so instead of a tree that may not hold at that state.
     */
    past?: boolean;
    /**
     * When set, require the returned derivation to come from the exact pinned materialized
     * revision and reject answers if the head or materialization moved.
     */
    pinnedMaterialization?: MaterializationPin | null;
    /** Refuse a derivation that does not describe the data of this commit. */
    atCommit?: number;
    /** Draw these triples on the canvas and highlight them. */
    onshow?: (triples: WhyTriple[]) => void;
    /** Open a resource the tree names. */
    onopen?: (iri: string) => void;
    onclose?: () => void;
    /** The modal drawer supplies the heading, close control, and focus management. */
    embedded?: boolean;
  } = $props();

  let result = $state<WhyResult | null>(null);
  let index = $state(0);
  let trees = $state<Derivation[]>([]);
  /** `ref` nodes being expanded, by id. */
  let expanding = $state(new Set<number>());
  let refError = $state('');
  /** The depth the trees were asked for, after a cut relation node was expanded. */
  let depthLimit = $state<number | undefined>(undefined);
  let announce = $state('');
  let ctl: AbortController | null = null;
  /** The requests of **Expand**, stopped when the explanation they belong to goes. */
  let refCtls = new Set<AbortController>();
  /** Counts the explanations loaded, so an expansion of an earlier one is dropped. */
  let generation = 0;
  let heading: HTMLHeadingElement | undefined = $state();

  function stopAll() {
    ctl?.abort();
    for (const c of refCtls) c.abort();
    refCtls = new Set();
    generation++;
    expanding = new Set();
  }

  async function load(
    t: WhyTriple,
    pin: MaterializationPin | null,
    read?: WhyContext,
    commit?: number,
  ) {
    stopAll();
    const c = (ctl = new AbortController());
    result = null;
    index = 0;
    trees = [];
    refError = '';
    depthLimit = undefined;
    try {
      const r = await explainTriple(ds, t, {
        maxTrees: MAX_TREES,
        source: pin ? 'materialized' : read?.source,
        profile: read?.profile,
        signal: c.signal,
      });
      if (c.signal.aborted) return;
      if (r.ok && pin) {
        const check = matchesPinnedMaterialization(r.explanation, pin);
        if (!check.ok) {
          result = { ok: false, kind: 'unavailable', message: check.message };
          announce = check.message;
          return;
        }
      }
      if (r.ok && commit !== undefined && !explainsCommit(r.explanation, commit)) {
        const message = `The branch changed after commit ${commit}, so this inference can no longer be explained as the preview read it.`;
        result = { ok: false, kind: 'unavailable', message };
        announce = message;
        return;
      }
      result = r;
      if (r.ok) {
        trees = r.explanation.trees;
        const top = trees[0]?.rule?.name;
        announce = `Derived by ${top ?? 'a rule'}, ${trees.length} derivation${trees.length === 1 ? '' : 's'}.`;
      } else announce = r.message;
    } catch (e) {
      if (!(e instanceof DOMException && e.name === 'AbortError')) throw e;
    }
  }

  $effect(() => {
    const t = triple;
    void ds;
    const atPast = past;
    const pin = pinnedMaterialization;
    const read = context;
    const commit = atCommit;
    untrack(() => {
      if (!atPast) return void load(t, pin, read, commit);
      stopAll();
      trees = [];
      index = 0;
      result = { ok: false, kind: 'unavailable', message: PAST };
      announce = PAST;
    });
  });
  $effect(() => {
    if (heading) heading.focus();
  });
  onDestroy(stopAll);

  const CHANGED =
    'The inferences have changed. Close Why? and open it again to see the current derivation.';
  const PAST =
    'Why? explains inferences at the latest commit only. Move the time slider to the latest commit to see how this edge was derived.';
  const explanation = $derived(result?.ok ? result.explanation : null);
  const tree = $derived(trees[index] ?? null);
  /** The syntax chosen for the proof, which its conclusion above follows too. */
  let chosen = $state<ProofSyntax | null>(null);
  let view = $state<'tree' | 'flow'>('tree');
  const syntax = $derived<ProofSyntax>(chosen ?? (iriForm.raw ? 'raw' : 'plain'));
  const name = $derived(tree ? proofNamer(tree, prefixes) : namer([triple], prefixes));
  const stale = $derived(explanation ? staleNote(explanation) : null);

  function next() {
    if (!trees.length) return;
    index = (index + 1) % trees.length;
    announce = `Derivation ${index + 1} of ${trees.length}, by ${trees[index]?.rule?.name ?? 'a rule'}.`;
  }

  function show() {
    if (tree) onshow?.(premiseTriples(tree));
  }

  /**
   * A cut relation node: no request can name a relation fact, so the panel asks for the
   * whole explanation again with a larger depth.
   */
  async function expandRelation(d: Derivation) {
    const depth = deeper(depthLimit, d.depth);
    if (depth === null) {
      refError = 'This derivation is deeper than the server explains.';
      return;
    }
    const at = index;
    const gen = generation;
    const c = new AbortController();
    refCtls.add(c);
    expanding = new Set([...expanding, d.id]);
    refError = '';
    try {
      // the same source as the trees, so that the answer is read the same way
      const source = explanation?.source;
      const r = await explainTriple(ds, triple, {
        maxTrees: MAX_TREES,
        maxDepth: depth,
        profile: context?.profile,
        source: source === 'rdfsOnRead' ? undefined : source,
        signal: c.signal,
      });
      if (gen !== generation) return;
      const pinCheck =
        r.ok && pinnedMaterialization
          ? matchesPinnedMaterialization(r.explanation, pinnedMaterialization)
          : { ok: true as const };
      if (!pinCheck.ok) refError = pinCheck.message;
      else if (r.ok && explanation && !sameRead(explanation, r.explanation)) refError = CHANGED;
      else if (r.ok) {
        result = r;
        trees = r.explanation.trees;
        index = Math.min(at, trees.length - 1);
        depthLimit = depth;
      } else refError = r.message;
    } catch (e) {
      if (!(e instanceof DOMException && e.name === 'AbortError')) throw e;
    } finally {
      refCtls.delete(c);
      if (gen === generation) {
        const e = new Set(expanding);
        e.delete(d.id);
        expanding = e;
      }
    }
  }

  /** A `ref` node: ask for its own derivation and put it in place. */
  async function expandRef(d: Derivation) {
    if (d.relation) return expandRelation(d);
    if (expanding.has(d.id)) return;
    // the tree the ref belongs to, which Next may leave while the request runs
    const at = index;
    const gen = generation;
    const c = new AbortController();
    refCtls.add(c);
    expanding = new Set([...expanding, d.id]);
    refError = '';
    try {
      const expected = explanation ? readFor(d, explanation) : null;
      const r = await explainTriple(ds, d.triple, {
        maxTrees: 1,
        profile: context?.profile,
        source: expected?.source === 'rdfsOnRead' ? undefined : expected?.source,
        signal: c.signal,
      });
      if (gen !== generation) return;
      const pinCheck =
        r.ok && pinnedMaterialization
          ? matchesPinnedMaterialization(r.explanation, pinnedMaterialization)
          : { ok: true as const };
      if (!pinCheck.ok) {
        refError = pinCheck.message;
      } else if (r.ok && expected && !sameRead(expected, r.explanation)) {
        refError = CHANGED;
      } else if (r.ok && r.explanation.trees[0]) {
        const sub = r.explanation.trees[0];
        // the new ids pass every tree's, since folds and expansions are keyed by id
        const floor = maxId(trees);
        trees = trees.map((t, i) => (i === at ? graft(t, d.id, sub, floor) : t));
      } else if (!r.ok) refError = r.message;
    } catch (e) {
      if (!(e instanceof DOMException && e.name === 'AbortError')) throw e;
    } finally {
      refCtls.delete(c);
      if (gen === generation) {
        const e = new Set(expanding);
        e.delete(d.id);
        expanding = e;
      }
    }
  }

  function onKey(e: KeyboardEvent) {
    if (!embedded && onclose && e.key === 'Escape' && !e.defaultPrevented) {
      e.preventDefault();
      e.stopPropagation();
      onclose();
    }
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<section
  class="why"
  class:embedded
  aria-label="Why is this inferred?"
  onkeydown={onKey}
  data-testid="why-panel"
>
  {#if !embedded}
    <div class="head">
      <h2 tabindex="-1" bind:this={heading}>
        <Icon name="info" size={15} /> Why is this inferred?
      </h2>
      <button
        class="btn sm icon ghost"
        aria-label="Close Why?"
        title="Close (Escape)"
        onclick={onclose}><Icon name="x" size={14} /></button
      >
    </div>
  {/if}
  <div class="target">
    <ProofFact {triple} {syntax} {name} {prefixes} {onopen} />
    {#if onshow}
      <button class="btn sm" disabled={!tree} onclick={show}>
        <Icon name="graph" size={13} /> Show on graph
      </button>
    {/if}
  </div>
  <div class="sr-only" aria-live="polite">{announce}</div>
  {#if !result}
    <p class="faint row pad"><span class="spinner"></span> Searching for a derivation…</p>
  {:else if !result.ok}
    <p class="msg pad" class:error-box={result.kind === 'error'} role="status">{result.message}</p>
  {:else if tree}
    {#if stale}<p class="stale pad" role="note"><Icon name="alert" size={13} /> {stale}</p>{/if}
    {#if explanation?.partial}<p class="pad faint" role="note">
        Partial derivation. {explanation.reason}
      </p>{/if}
    <!-- another explanation starts unfolded, and an expansion keeps the folds -->
    {#key result}
      <div class="proof">
        <ProofTree
          {tree}
          {prefixes}
          {onopen}
          {expanding}
          onexpand={expandRef}
          flowOptions={{
            sharedTrees: trees,
            stale: explanation?.stale,
            staleMessage: stale,
            partial: explanation?.partial,
            partialReason: explanation?.reason,
            readAtHead: explanation?.readAtHead,
            more: explanation?.more,
          }}
          bind:chosen
          bind:view
        />
      </div>
    {/key}
    {#if refError}<p class="msg pad" role="status">{refError}</p>{/if}
    <div class="foot">
      <span class="faint small">{footer(explanation!, index)}</span>
      <button
        class="btn sm"
        disabled={trees.length < 2}
        title={trees.length < 2
          ? 'No other derivation has a different top rule'
          : 'Show another derivation'}
        onclick={next}>Next</button
      >
    </div>
  {/if}
</section>

<style>
  .why {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: auto;
    background: var(--surface);
    border-bottom: 1px solid var(--border);
  }
  .why.embedded {
    flex: none;
    overflow: visible;
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 12px 16px 6px;
  }
  .head h2 {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: var(--fs-lg);
    margin: 0;
  }
  .target {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 4px 16px 10px;
  }
  .pad {
    padding: 4px 16px;
    margin: 0;
  }
  .stale {
    display: flex;
    gap: 6px;
    align-items: flex-start;
    color: var(--warn);
    font-size: var(--fs-sm);
  }
  .row {
    display: flex;
    align-items: baseline;
    gap: var(--sp-2);
  }
  .proof {
    padding: var(--sp-1) var(--sp-4) var(--sp-2);
  }
  .foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 16px 12px;
    border-top: 1px solid var(--border);
  }
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
    white-space: nowrap;
  }
  /* a phone: a full-height sheet, the tree indented 12 px per level */
  @media (max-width: 600px) {
    .why:not(.embedded) {
      position: fixed;
      inset: 0;
      z-index: 40;
      border: 0;
    }
  }
</style>
