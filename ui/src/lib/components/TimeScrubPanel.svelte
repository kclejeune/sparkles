<script lang="ts">
  // The History panel's scrubber: the time slider over the commits of a branch, and what the
  // commit under the handle changed in the class hierarchy, the entailments and the shape
  // violations. In compare mode the deltas span the two handles.
  import { onDestroy, untrack } from 'svelte';
  import type { EntailmentDiff, ShaclResult } from '$lib/api';
  import { fmtInt } from '$lib/format';
  import { marksComplete, marksSummary, type MeaningMarks } from '$lib/meaning-marks';
  import type { AxiomItem } from '$lib/ontology';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import {
    entailmentsText,
    hierarchyText,
    scrubReads,
    shapesText,
    type HierarchyDelta,
    type Severities,
    type ShapesDelta,
    type Surface,
  } from '$lib/time-scrub';
  import { TimeScrub } from '$lib/time-scrub.svelte';
  import EntailmentDiffView from './EntailmentDiffView.svelte';
  import TermView from './TermView.svelte';
  import TimeSlider, { type TimePosition } from './TimeSlider.svelte';

  let {
    target,
    memory = false,
    prefixes,
    marks,
    marksError = null,
    refreshKey = 0,
    onclose,
  }: {
    /** The dataset on its branch. The parent mounts a new panel for another one. */
    target: string;
    memory?: boolean;
    prefixes: PrefixMap;
    marks: MeaningMarks | null;
    marksError?: string | null;
    /** Bump to read the commits and the deltas again. */
    refreshKey?: number;
    onclose: () => void;
  } = $props();

  const scrub = new TimeScrub(untrack(() => scrubReads(target)));
  onDestroy(() => scrub.dispose());

  let slider = $state<TimeSlider>();

  // The slider alone says which commits to compare. It reads the catalog when it opens and
  // on each refresh, and a handle at the head follows it to the commit a write just made.
  const place = (c: TimePosition) => void scrub.move({ to: c.seq, from: c.fromSeq });
  $effect(() => {
    void refreshKey;
    untrack(() => scrub.hold());
  });

  function retry() {
    if (scrub.placed) return void scrub.refresh();
    scrub.hold();
    void slider?.reload();
  }

  // Play would run past a server that is down, one failed step after another
  $effect(() => {
    if (scrub.failed) slider?.fail();
  });

  /** Items of a list on screen. The counts cover all of them. */
  const SHOWN = 5;

  const outcome = <T>(name: string, s: Surface<T>, text: (v: T) => string) =>
    s.status === 'ready'
      ? `${name}: ${text(s.value)}.`
      : s.status === 'unavailable' || s.status === 'unsupported'
        ? `${name} ${s.status}. ${s.message}`
        : '';
  const announcement = $derived(
    scrub.busy
      ? ''
      : [
          scrub.range ? `Commit ${scrub.range.from} to ${scrub.range.to}.` : '',
          outcome('Class hierarchy', scrub.hierarchy, hierarchyText),
          outcome('Entailments', scrub.entailments, entailmentsText),
          outcome('Shape violations', scrub.shapes, shapesText),
        ]
          .filter(Boolean)
          .join(' '),
  );

  const severityText = (s: Severities) =>
    `${fmtInt(s.violation)} violations, ${fmtInt(s.warning)} warnings, ${fmtInt(s.info)} info`;
</script>

{#snippet card<T>(
  name: string,
  s: Surface<T>,
  text: (v: T) => string,
  body: import('svelte').Snippet<[T]>,
)}
  <section
    class="card"
    aria-label={name}
    aria-busy={s.status === 'loading' || s.status === 'stale'}
    data-state={s.status}
  >
    <header>
      <h3>{name}</h3>
      {#if s.status === 'loading'}
        <span class="faint row"><span class="spinner"></span> Loading…</span>
      {:else if s.status === 'stale'}
        <span class="badge warn" title="These changes are of other commits than the slider names"
          >stale</span
        >
        <span class="spinner"></span>
      {:else if s.status === 'unavailable'}
        <span class="badge danger">unavailable</span>
      {:else if s.status === 'unsupported'}
        <span class="badge">unsupported</span>
      {/if}
    </header>
    {#if s.status === 'ready' || s.status === 'stale'}
      <p class="faint small">commit {s.range.from} → commit {s.range.to}</p>
      <div class="value" class:old={s.status === 'stale'}>
        <p class="mono total">{text(s.value)}</p>
        {@render body(s.value)}
      </div>
    {:else if s.status !== 'loading'}
      <p class="muted">{s.message}</p>
      {#if s.status === 'unavailable'}
        {#if s.detail}<p class="faint">{s.detail}</p>{/if}
        {#if s.retry}
          <button class="btn sm" onclick={retry}>Retry</button>
        {/if}
      {/if}
    {/if}
  </section>
{/snippet}

{#snippet more(n: number)}
  {#if n > SHOWN}<li class="faint">and {fmtInt(n - SHOWN)} more</li>{/if}
{/snippet}

{#snippet axiom(sign: string, x: AxiomItem)}
  {@const { subClass, superClass } = x.axiom}
  <li class="mono">
    {sign}
    {#if x.type === 'SubClassOf' && typeof subClass === 'string' && typeof superClass === 'string'}
      {displayIri(subClass, prefixes)} ⊑ {displayIri(superClass, prefixes)}
    {:else}{x.ofn}{/if}
  </li>
{/snippet}

{#snippet hierarchyBody(d: HierarchyDelta)}
  {#if d.truncated}
    <p class="faint">The server listed part of the axioms. The counts are lower bounds.</p>
  {/if}
  <ul>
    {#each d.classesAdded.slice(0, SHOWN) as c (c)}
      <li class="mono">+ {displayIri(c, prefixes)}</li>
    {/each}
    {@render more(d.classesAdded.length)}
    {#each d.classesRemoved.slice(0, SHOWN) as c (c)}
      <li class="mono">− {displayIri(c, prefixes)}</li>
    {/each}
    {@render more(d.classesRemoved.length)}
    {#each d.linksAdded.slice(0, SHOWN) as x, i (i)}{@render axiom('+', x)}{/each}
    {@render more(d.linksAdded.length)}
    {#each d.linksRemoved.slice(0, SHOWN) as x, i (i)}{@render axiom('−', x)}{/each}
    {@render more(d.linksRemoved.length)}
  </ul>
  {#if d.otherAdded || d.otherRemoved}
    <p class="faint">
      Other axioms +{fmtInt(d.otherAdded)} −{fmtInt(d.otherRemoved)}
    </p>
  {/if}
  <p class="faint small">Asserted axioms of the default graph and its imports.</p>
{/snippet}

{#snippet entailmentsBody(d: EntailmentDiff)}
  {#each d.warnings as w, i (i)}<p class="faint">{w}</p>{/each}
  {#if d.newFindings.length}
    <p>
      {fmtInt(d.newFindings.length)} new inconsistency {d.newFindings.length === 1
        ? 'finding'
        : 'findings'}{d.findingsComplete ? '' : ' so far'}
    </p>
  {/if}
  {#if d.added || d.removed}
    <details>
      <summary>Show the changes</summary>
      <EntailmentDiffView diff={d} {prefixes} />
    </details>
  {/if}
{/snippet}

{#snippet result(sign: string, r: ShaclResult)}
  <li>
    <span aria-hidden="true">{sign}</span>
    <TermView term={r.focusNode} {prefixes} />
    <span class="faint"
      >{r.messages[0] ?? displayIri(String(r.sourceConstraintComponent.value), prefixes)}</span
    >
  </li>
{/snippet}

{#snippet shapesBody(d: ShapesDelta)}
  <p class="faint">After: {severityText(d.after)}.</p>
  {#if d.introduced.length}
    <h4>Introduced · {fmtInt(d.introduced.length)}</h4>
    <ul>
      {#each d.introduced.slice(0, SHOWN) as r, i (i)}{@render result('+', r)}{/each}
      {@render more(d.introduced.length)}
    </ul>
  {/if}
  {#if d.resolved.length}
    <h4>Resolved · {fmtInt(d.resolved.length)}</h4>
    <ul>
      {#each d.resolved.slice(0, SHOWN) as r, i (i)}{@render result('−', r)}{/each}
      {@render more(d.resolved.length)}
    </ul>
  {/if}
{/snippet}

<div class="scrub">
  <TimeSlider
    bind:this={slider}
    ds={target}
    {memory}
    {marks}
    {refreshKey}
    busy={scrub.busy}
    lastReadMs={scrub.lastReadMs}
    {announcement}
    label="Meaning"
    onpreview={() => scrub.hold()}
    onresolve={place}
    onchange={place}
    onloaderror={(e) => scrub.lost(e)}
    {onclose}
  />
  <div class="controls">
    <div class="legend faint small">
      {#if marks}
        <span class="key"
          ><svg width="8" height="8" aria-hidden="true"
            ><rect x="1" y="1" width="6" height="6" class="meaning" /></svg
          > changed ontology, rules or shapes</span
        >
        {#if !marksComplete(marks)}
          <span class="key"
            ><svg width="8" height="8" aria-hidden="true"
              ><circle cx="4" cy="4" r="2.6" class="unclassified" /></svg
            > not classified</span
          >
        {/if}
        <span>{marksSummary(marks)}</span>
      {:else if marksError}
        <span class="error-text">Commits are not marked. {marksError}</span>
      {:else}
        <span>Reading which commits changed meaning…</span>
      {/if}
    </div>
    <span class="spacer"></span>
    <div class="segmented" role="group" aria-label="Rules and shapes used">
      <button
        aria-pressed={scrub.meaning === 'current'}
        title="Read both commits under the rules and shapes in force now"
        onclick={() => void scrub.setMeaning('current')}>Current meaning</button
      >
      <button
        aria-pressed={scrub.meaning === 'recorded'}
        title="Read each commit under the rules and shapes in force when it was made"
        onclick={() => void scrub.setMeaning('recorded')}>Recorded meaning</button
      >
    </div>
  </div>
  <div class="cards">
    {@render card('Class hierarchy', scrub.hierarchy, hierarchyText, hierarchyBody)}
    {@render card('Entailments', scrub.entailments, entailmentsText, entailmentsBody)}
    {@render card('Shape violations', scrub.shapes, shapesText, shapesBody)}
  </div>
</div>

<style>
  .scrub {
    border-bottom: 1px solid var(--border);
  }
  .controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2) var(--sp-3);
    padding: var(--sp-2) var(--sp-3) 0;
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-1) var(--sp-3);
  }
  .key {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-1);
  }
  .meaning {
    fill: var(--inferred);
  }
  .unclassified {
    fill: none;
    stroke: var(--text-3);
    stroke-dasharray: 1.5 1.2;
  }
  .error-text {
    color: var(--danger);
  }
  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(240px, 100%), 1fr));
    gap: var(--sp-3);
    padding: var(--sp-3);
  }
  .card {
    min-width: 0;
    padding: var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
  }
  .card header {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }
  .row {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-1);
  }
  h3,
  h4,
  p {
    margin: 0;
  }
  h3 {
    font-size: var(--fs);
  }
  h4 {
    margin-top: var(--sp-2);
    font-size: var(--fs-sm);
  }
  .card p {
    margin-top: var(--sp-1);
    overflow-wrap: anywhere;
  }
  .total {
    font-weight: 600;
  }
  .old {
    opacity: 0.55;
  }
  ul {
    margin: var(--sp-1) 0 0;
    padding: 0;
    list-style: none;
    overflow-wrap: anywhere;
  }
</style>
