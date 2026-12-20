<script lang="ts">
  import { onMount } from 'svelte';
  import {
    readKeptClassification,
    validateKeptSelection,
    CLASSIFICATION_DISPLAY_CAP,
    type ClassificationName,
    type ClassificationPart,
    type ClassificationResult,
    type ClassificationScope,
  } from '$lib/classification-read';
  import WhyDrawer, { type WhyDrawerTarget } from './WhyDrawer.svelte';
  import KeptRelations from './KeptRelations.svelte';

  let {
    view,
    source,
    part,
    about,
    onopen,
    depth = 0,
  }: {
    view: ClassificationScope;
    source: ClassificationResult;
    part: ClassificationPart;
    about?: string;
    onopen?: (iri: string) => void;
    depth?: number;
  } = $props();
  const controller = new AbortController();
  let rows = $state<ClassificationName[]>([]);
  let next = $state<number | null>(0);
  let loading = $state(false);
  let error = $state('');
  let proof = $state<WhyDrawerTarget | null>(null);
  let expanded = $state<string[]>([]);
  const frame = $derived(
    part === 'types' || part.endsWith('Parents') || part.endsWith('Equivalents'),
  );
  const title = $derived(
    part === 'types'
      ? 'Direct types'
      : part === 'typeRoots'
        ? 'Types with individuals'
        : part.endsWith('Parents')
          ? 'Direct superproperties'
          : part.endsWith('Equivalents')
            ? 'Equivalent properties'
            : 'Property hierarchy',
  );
  const children = $derived(
    part === 'typeRoots'
      ? 'members'
      : part.startsWith('object')
        ? 'objectChildren'
        : 'dataChildren',
  );
  async function more() {
    if (loading || next == null || next >= CLASSIFICATION_DISPLAY_CAP) return;
    loading = true;
    error = '';
    try {
      const offset = next;
      const answer = await readKeptClassification(
        view,
        { part, about, offset, resultId: source.resultId, assertions: source.assertions },
        controller.signal,
      );
      if (controller.signal.aborted) return;
      validateKeptSelection(answer, view, source);
      const { result, page } = answer;
      if (
        answer.status !== 'available' ||
        !result ||
        !source.resultId ||
        result.resultId !== source.resultId ||
        result.sourceFingerprint !== source.sourceFingerprint ||
        result.contentFingerprint !== source.contentFingerprint ||
        page?.part !== part ||
        page.about !== (about ?? null) ||
        page.offset !== offset ||
        page.items.length > 100 ||
        page.items.some((item) => !('iri' in item) || !item.iri) ||
        (page.nextOffset != null &&
          (page.nextOffset <= offset || page.nextOffset !== offset + page.items.length))
      ) {
        throw new Error('The classification changed. Refresh this view.');
      }
      rows.push(...(page.items as ClassificationName[]));
      next = page.nextOffset;
    } catch (e) {
      if (!controller.signal.aborted)
        error = e instanceof Error ? e.message : 'Could not read this classification.';
    } finally {
      loading = false;
    }
  }
  onMount(() => {
    void more();
    return () => controller.abort();
  });
</script>

{#if !depth}<strong>{title}</strong>{/if}
<ul>
  {#each rows as row, offset (row.iri)}
    <li>
      {#if !frame && depth < 64 && (part === 'typeRoots' || row.children)}
        <button
          class="btn xs ghost"
          aria-expanded={expanded.includes(row.iri)}
          aria-label="Toggle {row.iri}"
          onclick={() =>
            (expanded = expanded.includes(row.iri)
              ? expanded.filter((i) => i !== row.iri)
              : [...expanded, row.iri])}
        >
          {expanded.includes(row.iri) ? '−' : '+'}
        </button>
      {/if}
      {#if onopen && part !== 'typeRoots'}
        <button class="btn xs ghost" title={row.iri} onclick={() => onopen?.(row.iri)}
          >{row.label ?? row.iri}</button
        >
      {:else}<span title={row.iri}>{row.label ?? row.iri}</span>{/if}
      {#if frame && about && source.justifications === 'partial'}
        <button
          class="btn xs ghost"
          onclick={(e) => {
            if (about)
              proof = {
                kind: 'ontology',
                opener: e.currentTarget,
                clause: { view, source, part, about, iri: row.iri, offset },
              };
          }}>Why?</button
        >
      {/if}
      {#if expanded.includes(row.iri)}
        <KeptRelations {view} {source} part={children} about={row.iri} {onopen} depth={depth + 1} />
      {/if}
    </li>
  {/each}
</ul>
{#if error}<p role="alert">{error}</p>{/if}
{#if loading}<p>Reading classification…</p>
{:else if next != null}
  {#if next >= CLASSIFICATION_DISPLAY_CAP}<p>
      Display limited to {CLASSIFICATION_DISPLAY_CAP} rows.
    </p>
  {:else}<button class="btn xs ghost" onclick={more}>{error ? 'Retry' : 'Show more'}</button>{/if}
{:else if !rows.length}<p>None in this classification.</p>{/if}
{#if proof}<WhyDrawer
    ds={view.target}
    target={proof}
    {onopen}
    onclose={() => (proof = null)}
  />{/if}

<style>
  ul {
    list-style: none;
    padding-inline-start: 0.75rem;
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
