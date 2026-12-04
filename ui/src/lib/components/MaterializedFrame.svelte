<script lang="ts">
  import { tick, untrack } from 'svelte';
  import { MaterializedFrame } from '$lib/materialized-frame.svelte';
  import { INFERRED_GRAPH, type InferredPins } from '$lib/inferred-read';
  import { iriForm } from '$lib/iri-form.svelte';
  import type { AxiomItem, EntityKind, ManchesterToken } from '$lib/ontology';
  import { displayName } from '$lib/browse';
  import { materializedClauses, type MaterializedRow } from '$lib/materialized-clauses';
  import type { KeptEntityKind } from '$lib/classification-read';
  import type { PrefixMap } from '$lib/rdf';
  import type { WhyTriple } from '$lib/why';
  import MaterializationNotice from './MaterializationNotice.svelte';
  import KeptCoverageNotice from './KeptCoverageNotice.svelte';
  import WhyPanel from './WhyPanel.svelte';
  let {
    target,
    graph,
    imports = true,
    mode = 'lenient',
    kind,
    iri,
    commit,
    items,
    pins,
    prefixes = {},
    explainSupported = false,
    href,
    onopen,
  }: {
    target: string;
    graph: string | null;
    imports?: boolean;
    mode?: 'lenient' | 'strict';
    kind: EntityKind;
    iri: string;
    commit: number | null;
    items: AxiomItem[];
    pins?: InferredPins;
    /** The page's prefixes. Without them names fall back to labels and complete IRIs. */
    prefixes?: PrefixMap;
    /** Whether the server's explain route returns a verifiable materialization `sourceId`. */
    explainSupported?: boolean;
    href?: (iri: string) => string | null;
    onopen?: (iri: string) => void;
  } = $props();
  const model = new MaterializedFrame();
  let revision = $state(0);
  let hideAsserted = $state(false);
  let explaining = $state<{
    key: string;
    ofn: string;
    triple: WhyTriple;
    alsoAsserted: boolean;
  } | null>(null);
  let explainTrigger: HTMLElement | null = null;
  let frameHeading: HTMLHeadingElement | undefined = $state();
  let drawerEl: HTMLDivElement | undefined = $state();
  $effect(() => {
    const view =
      commit == null
        ? null
        : {
            target,
            selection: { graph, imports },
            mode,
            iri,
            commit,
            languages: [...iriForm.languages],
          };
    const capturedPins = pins;
    explaining = null;
    explainTrigger = null;
    untrack(() => model.reset(view, capturedPins));
  });
  $effect(() => () => model.drop());
  $effect(() => {
    if ((!explainSupported && explaining) || (hideAsserted && explaining?.alsoAsserted)) {
      const focusInside =
        typeof document !== 'undefined' && !!drawerEl?.contains(document.activeElement);
      untrack(() => closeExplain(focusInside));
    }
  });
  const asserted = $derived(
    new Set(items.filter((item) => item.graph !== INFERRED_GRAPH).map((item) => item.ofn)),
  );
  const inferred = $derived(
    model.page?.axioms.filter((item) => item.graph === INFERRED_GRAPH) ?? [],
  );
  // Labels come from the same pinned read as the rows, so a name never mixes sources.
  const name = (i: string) => displayName(i, model.page?.names, prefixes);
  const frame = $derived(materializedClauses(kind, iri, inferred, asserted, name, prefixes));
  const keptKind = $derived<KeptEntityKind | undefined>(
    kind === 'Class' ||
      kind === 'ObjectProperty' ||
      kind === 'DataProperty' ||
      kind === 'NamedIndividual'
      ? kind
      : undefined,
  );
  const visibleClauses = $derived(
    hideAsserted
      ? frame.clauses
          .map((c) => ({ ...c, rows: c.rows.filter((r) => !r.alsoAsserted) }))
          .filter((c) => c.rows.length > 0)
      : frame.clauses,
  );
  const visibleOther = $derived(
    hideAsserted ? frame.other.filter((r) => !r.alsoAsserted) : frame.other,
  );
  const listed = $derived(
    frame.clauses.reduce((n, c) => n + c.rows.length, 0) + frame.other.length,
  );
  const visibleListed = $derived(
    visibleClauses.reduce((n, c) => n + c.rows.length, 0) + visibleOther.length,
  );
  function closeExplain(restoreFocus = false) {
    const trigger = explainTrigger;
    explaining = null;
    explainTrigger = null;
    if (restoreFocus) {
      void tick().then(() => {
        if (trigger?.isConnected) trigger.focus();
        else frameHeading?.focus();
      });
    }
  }
  function toggleExplain(rowKey: string, row: MaterializedRow, trigger: HTMLElement | null = null) {
    if (!row.whyTriple) return;
    if (explaining?.key === rowKey) {
      closeExplain(true);
      return;
    }
    explainTrigger = trigger;
    explaining = {
      key: rowKey,
      ofn: row.ofn,
      triple: row.whyTriple,
      alsoAsserted: row.alsoAsserted,
    };
  }
</script>

{#snippet tokens(
  ts: ManchesterToken[],
)}{#each ts as t, i (i)}{#if t.role === 'name' && t.iri}{@const to =
        t.iri}{#if to !== iri && href?.(to)}<a class="iri-link" href={href(to)} title={to}
          >{name(to)}</a
        >{:else if to !== iri && onopen}<button
          class="iri-link"
          title={to}
          onclick={() => onopen?.(to)}>{name(to)}</button
        >{:else}<span title={to}>{name(to)}</span>{/if}{:else if t.role === 'kw'}<span class="kw"
        >{t.text}</span
      >{:else}{t.text}{/if}{/each}{/snippet}

<section class="materialized-frame" aria-label="Materialized inferred axioms" aria-live="polite">
  <div class="heading">
    <h3 tabindex="-1" bind:this={frameHeading}>Materialized inferred axioms</h3>
    <button
      class="btn sm ghost"
      disabled={commit == null || model.loading}
      onclick={() => {
        revision++;
        explaining = null;
        void model.refresh();
      }}>Read again</button
    >
  </div>
  {#if kind !== 'Class'}
    <KeptCoverageNotice
      {target}
      {graph}
      {imports}
      {mode}
      {commit}
      kind={keptKind}
      {pins}
      {revision}
    />
  {/if}
  {#if commit == null}<p>Waiting for the displayed source commit.</p>
  {:else if model.loading}<p>Reading materialized facts…</p>{/if}
  {#if model.error}<p class="error-box" role="alert">
      Could not read materialized facts: {model.error}
    </p>
    <p>A matching fresh materialization must already exist. This read does not run reasoning.</p>
  {/if}
  {#if model.page?.inferenceSource}
    <MaterializationNotice source={model.page.inferenceSource} />
    <div class="provenance-bar">
      <p class="note">These rows come from <code>{INFERRED_GRAPH}</code> and are read only.</p>
      {#if listed > 0 && frame.alsoAssertedCount > 0}
        <div class="provenance-controls">
          <span class="summary-counts" role="status">
            {frame.inferredOnlyCount} inferred only · {frame.alsoAssertedCount} also asserted
          </span>
          <label class="filter-toggle">
            <input type="checkbox" bind:checked={hideAsserted} />
            Hide also asserted
          </label>
        </div>
      {/if}
    </div>
    {#each visibleClauses as clause (clause.id)}
      <div class="clause" data-section={`materialized-${clause.id}`}>
        <strong>{clause.word}:</strong>
        <ul>
          {#each clause.rows as row, i (`${clause.id}:${row.ofn}:${i}`)}
            {@const rowKey = `${clause.id}:${row.ofn}:${i}`}
            <li title={row.ofn}>
              {@render tokens(row.tokens)}<span class="badge inferred">Inferred</span
              >{#if row.alsoAsserted}<span
                  class="badge asserted"
                  title="Also stated in the asserted frame">Asserted</span
                >{/if}{#if explainSupported && row.whyTriple}<button
                  type="button"
                  class="explain-btn"
                  aria-expanded={explaining?.key === rowKey}
                  aria-label="Explain derivation for {row.ofn}"
                  onclick={(e) => toggleExplain(rowKey, row, e.currentTarget)}
                  >{explaining?.key === rowKey ? 'Hide explanation' : 'Explain'}</button
                >{/if}
            </li>
          {/each}
        </ul>
      </div>
    {/each}
    {#if visibleOther.length}
      <div class="clause" data-section="materialized-other">
        <strong>Other axioms:</strong>
        <ul>
          {#each visibleOther as row, i (`other:${row.ofn}:${i}`)}
            {@const rowKey = `other:${row.ofn}:${i}`}
            <li>
              <code>{row.ofn}</code><span class="badge inferred">Inferred</span
              >{#if row.alsoAsserted}<span
                  class="badge asserted"
                  title="Also stated in the asserted frame">Asserted</span
                >{/if}{#if explainSupported && row.whyTriple}<button
                  type="button"
                  class="explain-btn"
                  aria-expanded={explaining?.key === rowKey}
                  aria-label="Explain derivation for {row.ofn}"
                  onclick={(e) => toggleExplain(rowKey, row, e.currentTarget)}
                  >{explaining?.key === rowKey ? 'Hide explanation' : 'Explain'}</button
                >{/if}
            </li>
          {/each}
        </ul>
      </div>
    {/if}
    {#if explainSupported && explaining}
      <div
        class="explain-drawer"
        role="region"
        aria-label="Materialized derivation explanation"
        bind:this={drawerEl}
      >
        <WhyPanel
          ds={target}
          triple={explaining.triple}
          {prefixes}
          pinnedMaterialization={{
            sourceId: model.page.inferenceSource.sourceId,
            commit: model.page.inferenceSource.commit,
            producerCommit: model.page.inferenceSource.producerCommit,
            profile: model.page.inferenceSource.profile,
          }}
          {onopen}
          onclose={() => closeExplain(true)}
        />
      </div>
    {/if}
    {#if !listed}<p class="note">
        No materialized axioms beyond trivial ones were returned for this entity. This does not
        establish that no other entailments exist.
      </p>
    {:else if hideAsserted && !visibleListed}<p class="note">
        Every materialized axiom for this entity is also asserted in the input graph.
      </p>{/if}
    {#if frame.trivial}<p class="note">
        {frame.trivial === 1 ? 'One trivial entailment' : `${frame.trivial} trivial entailments`},
        such as a property's subproperty relation to itself or a type of owl:Thing, {frame.trivial ===
        1
          ? 'is'
          : 'are'} not listed.
      </p>{/if}
    {#if model.page.statementsTruncated || model.page.warnings?.length}
      <p class="note">
        The frame may omit facts because its statement limit or supported axiom mapping was reached.
      </p>
      {#each model.page.warnings ?? [] as warning, i (i)}<p class="note">{warning}</p>{/each}
    {/if}
  {/if}
</section>

<style>
  .materialized-frame {
    margin-top: var(--sp-4);
    overflow-wrap: anywhere;
  }
  .heading {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  h3 {
    margin: 0;
    outline: none;
  }
  h3:focus-visible {
    box-shadow: var(--focus);
    border-radius: var(--r-sm, 4px);
  }
  .provenance-bar {
    display: grid;
    gap: 6px;
    margin-block: var(--sp-2);
  }
  .provenance-bar > p {
    margin: 0;
  }
  .provenance-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-3);
    font-size: 0.8rem;
    color: var(--text-2);
  }
  .summary-counts {
    font-weight: 500;
  }
  .filter-toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    cursor: pointer;
  }
  .clause {
    margin-block: var(--sp-3);
  }
  ul {
    margin: var(--sp-1) 0 0;
    padding-left: 1.25rem;
  }
  li {
    margin: var(--sp-1) 0;
    overflow-wrap: anywhere;
  }
  .kw {
    color: var(--kw);
    font-weight: 600;
    font-style: italic;
  }
  .iri-link {
    all: unset;
    color: var(--iri);
    cursor: pointer;
  }
  a.iri-link:hover,
  button.iri-link:hover {
    text-decoration: underline;
  }
  .iri-link:focus-visible {
    box-shadow: var(--focus);
  }
  .badge {
    display: inline-block;
    font-size: 0.7rem;
    font-weight: 500;
    padding: 0 6px;
    border-radius: 999px;
    margin-left: 0.4rem;
    vertical-align: middle;
  }
  .badge.inferred {
    color: var(--spark-ink, var(--text-2));
    background: var(--spark-soft, var(--hover));
  }
  .badge.asserted {
    color: var(--text-2);
    border: 1px solid var(--border);
    background: transparent;
  }
  .explain-btn {
    border: 0;
    background: none;
    color: var(--iri);
    font-size: 0.75rem;
    cursor: pointer;
    margin-left: 0.4rem;
    padding: 1px 4px;
    border-radius: var(--r-sm, 4px);
  }
  .explain-btn:hover {
    text-decoration: underline;
    background: var(--hover);
  }
  .explain-btn:focus-visible {
    box-shadow: var(--focus);
    outline: none;
  }
  .explain-drawer {
    margin-top: var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r-sm, 6px);
    overflow: hidden;
  }
  .note {
    color: var(--text-2);
    font-size: 0.85rem;
  }
</style>
