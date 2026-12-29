<script lang="ts">
  // One fact of a proof in the chosen syntax. Entities stay links in every syntax. Only the
  // plain syntax leaves a term to TermView, which then ignores the page's Raw RDF switch.
  import type { PrefixMap } from '$lib/rdf';
  import {
    manchesterParts,
    plainParts,
    rawParts,
    type Namer,
    type ProofSyntax,
  } from '$lib/proof-text';
  import type { WhyTriple } from '$lib/why';
  import TermView from './TermView.svelte';

  let {
    triple,
    syntax,
    name,
    prefixes,
    onopen,
  }: {
    triple: WhyTriple;
    syntax: ProofSyntax;
    name: Namer;
    prefixes: PrefixMap;
    onopen?: (iri: string) => void;
  } = $props();
  const parts = $derived(
    syntax === 'raw'
      ? rawParts(triple)
      : syntax === 'manchester'
        ? manchesterParts(triple, prefixes)
        : plainParts(triple, name, prefixes),
  );
</script>

<span class="fact" class:mono={syntax !== 'plain'} data-syntax={syntax}
  >{#each parts as part, i (i)}{#if typeof part === 'string'}{part}{:else if part.term.type === 'uri'}{@const iri =
        part.term.value}{#if onopen && part.term !== triple.p}<button
          type="button"
          class="link"
          title={iri}
          onclick={() => onopen(iri)}>{part.text}</button
        >{:else}<span class:entity={part.term !== triple.p} title={iri}>{part.text}</span
        >{/if}{:else if part.text}{part.text}{:else}<TermView
        term={part.term}
        {prefixes}
        {onopen}
        raw={false}
      />{/if}{/each}</span
>

<style>
  .fact {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .entity {
    color: var(--iri);
  }
  .link {
    all: unset;
    color: var(--iri);
    cursor: pointer;
    border-radius: var(--r-sm);
  }
  .link:hover {
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .link:focus-visible {
    box-shadow: var(--focus);
  }
</style>
