<script lang="ts">
  import type { Term } from '$lib/api';
  import TermView from './TermView.svelte';
  import { iriForm } from '$lib/iri-form.svelte';
  import { displayEntity, isVectorLiteral, toSparql, type PrefixMap } from '$lib/rdf';
  import { humanLiteral, rawTitle, truncateMiddle } from '$lib/term-format';

  let {
    term,
    prefixes,
    onopen,
    full = false,
    expandable = false,
    labels,
    raw,
  }: {
    term: Term | null | undefined;
    labels?: ReadonlyMap<string, import('$lib/ontology').Lit[]>;
    prefixes: PrefixMap;
    onopen?: (iri: string) => void;
    /** Show the full IRI instead of the prefixed form. */
    full?: boolean;
    /** Vector literals can be clicked to show every component (else: in the tooltip). */
    expandable?: boolean;
    /** Write RDF syntax or the form for reading, whatever the page's Raw RDF switch says. */
    raw?: boolean;
  } = $props();

  const exact = $derived(raw ?? iriForm.raw);

  let expanded = $state(false);
  const human = $derived(term?.type === 'literal' ? humanLiteral(term, prefixes) : null);
  const name = $derived.by(() => {
    if (term?.type !== 'uri') return '';
    if (exact) return toSparql(term);
    if (full || iriForm.full) return term.value;
    const shown = displayEntity(term.value, prefixes, labels?.get(term.value));
    // a label or prefixed name is shown whole, and only a bare IRI loses its middle
    return shown === term.value ? truncateMiddle(shown) : shown;
  });
</script>

{#if !term}
  <span class="unbound">—</span>
{:else if term.type === 'uri'}
  {#if onopen}
    <button class="link t-iri" title={term.value} onclick={() => onopen(term.value)}>
      {name}
    </button>
  {:else}
    <span class="t-iri" title={term.value}>{name}</span>
  {/if}
{:else if term.type === 'bnode'}
  <span class="t-bnode">_:{term.value}</span>
{:else if term.type === 'triple'}
  {@const parts = [term.value.subject, term.value.predicate, term.value.object]}
  <span class="quoted" title={rawTitle(term)}
    >{exact ? '<<( ' : '«'}{#each parts as part, i (i)}{#if i}{' '}{/if}<TermView
        term={part}
        {prefixes}
        {onopen}
        {labels}
        {full}
        {raw}
      />{/each}{exact ? ' )>>' : '»'}</span
  >
{:else if exact}
  <span class="t-literal lit raw">{toSparql(term)}</span>
{:else if human && expandable && isVectorLiteral(term)}
  <button
    class="vec t-literal"
    class:open={expanded}
    title={expanded ? 'Collapse' : term.value}
    aria-expanded={expanded}
    onclick={() => (expanded = !expanded)}>{expanded ? term.value : human.text}</button
  >
{:else if human}
  {#if human.kind === 'boolean'}
    <span class="badge bool" class:ok={human.text === 'true'} title={human.title}>{human.text}</span
    >
  {:else if human.text === ''}
    <span class="lit blank" title={human.title}>empty text</span>
  {:else}
    <span
      class="t-literal lit"
      class:num={human.kind === 'number'}
      title={human.title}
      lang={human.lang}
      dir={human.dir}>{human.text}</span
    >
  {/if}{#if human.lang}<span
      class="tag"
      title="Language {human.lang}{human.dir ? `, base direction ${human.dir}` : ''}"
      >{human.lang}{human.dir ? `--${human.dir}` : ''}</span
    >{:else if human.datatype}<span
      class="meta"
      class:malformed={human.kind === 'malformed'}
      title={human.kind === 'malformed' ? human.title : term.datatype}>{human.datatype}</span
    >{/if}
{/if}

<style>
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
  .link:focus-visible,
  .vec:focus-visible {
    box-shadow: var(--focus);
  }
  .vec {
    all: unset;
    cursor: pointer;
    border-radius: var(--r-sm);
    border-bottom: 1px dotted currentColor;
    color: var(--literal);
  }
  .vec.open {
    border-bottom: 0;
    word-break: break-all;
  }
  .meta {
    color: var(--text-3);
    font-size: var(--fs-xs);
    margin-left: var(--sp-1);
  }
  .meta.malformed {
    color: var(--warn);
  }
  .tag {
    margin-left: var(--sp-1);
    padding: 0 var(--sp-1);
    border-radius: var(--r-sm);
    background: var(--surface-3);
    color: var(--text-2);
    font-size: var(--fs-xs);
  }
  .num {
    font-variant-numeric: tabular-nums;
  }
  .blank {
    color: var(--text-3);
    font-style: italic;
  }
  .unbound {
    color: var(--text-3);
  }
  .quoted {
    color: var(--text-2);
  }
</style>
