<script lang="ts">
  // The provenance of one remembered fact, behind a disclosure: when it held, when the
  // store recorded and dropped it, and the RDF 1.2 reifier that says so.
  import type { RecallCitation, RecallSuperseded } from '$lib/ask-api';
  import { parseCompact } from '$lib/compact';
  import { factRdf, interval } from '$lib/memory';
  import type { PrefixMap } from '$lib/rdf';
  import RdfDisclosure from './RdfDisclosure.svelte';
  import TermView from './TermView.svelte';

  let {
    fact,
    record,
    prefixes,
    onopen,
  }: {
    fact: { s: string; p: string; o: string };
    record?: RecallCitation | RecallSuperseded;
    prefixes: PrefixMap;
    onopen?: (iri: string) => void;
  } = $props();
  const valid = $derived(
    record && 'validFrom' in record ? { from: record.validFrom, to: record.validTo } : undefined,
  );
  const rdf = $derived(factRdf(fact, record, prefixes));
  const dropped = $derived(record && 'invalidatedAt' in record ? record.invalidatedAt : undefined);
</script>

<RdfDisclosure summary="Inspect RDF & provenance" rdf={rdf ?? undefined}>
  <dl>
    <dt>Held in the world</dt>
    <dd>{interval(valid?.from, valid?.to)}</dd>
    <dt>Held in the store</dt>
    <dd>{interval(record?.at, dropped)}</dd>
    {#if record?.source}
      <dt>Derived from</dt>
      <dd>
        <TermView term={parseCompact(record.source, prefixes)} {prefixes} {onopen} />
      </dd>
    {/if}
    {#if record?.graph}
      <dt>Graph</dt>
      <dd class="mono">{record.graph}</dd>
    {/if}
  </dl>
  {#if rdf === null}
    <p class="faint">
      Recall shortened a term of this fact, so its exact RDF is not available here.
    </p>
  {:else if !record?.reifier}
    <p class="faint">No reifier was supplied, so only the asserted triple is shown.</p>
  {/if}
</RdfDisclosure>

<style>
  dl {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: var(--sp-half) var(--sp-3);
    margin: 0;
    font-size: var(--fs-xs);
  }
  dt {
    color: var(--text-2);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  p {
    margin: 0;
    font-size: var(--fs-xs);
  }
</style>
