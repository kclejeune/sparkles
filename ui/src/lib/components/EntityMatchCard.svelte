<script lang="ts">
  // One possible match: the entity it proposes first, how far the attributes agree, and the
  // reviewer's three answers, which decide this proposal and not a whole cluster. The RDF waits behind a disclosure.
  import {
    entityName,
    matchRdf,
    viewMatch,
    type Disposition,
    type EntityMatch,
    type EntityStatement,
  } from '$lib/entity-resolution';
  import { iriForm } from '$lib/iri-form.svelte';
  import { predicateWords, principalName } from '$lib/memory';
  import { shorten, type PrefixMap } from '$lib/rdf';
  import RdfDisclosure from './RdfDisclosure.svelte';
  import TermView from './TermView.svelte';

  let {
    match,
    statements,
    prefixes,
    canWrite = true,
    busy = null,
    error = null,
    ondecide,
    onopen,
  }: {
    match: EntityMatch;
    statements: readonly EntityStatement[];
    prefixes: PrefixMap;
    canWrite?: boolean;
    /** The answer being recorded. */
    busy?: Disposition | null;
    error?: string | null;
    ondecide: (d: Disposition) => void;
    onopen?: (iri: string) => void;
  } = $props();

  const view = $derived(viewMatch(match, statements));
  const title = $derived(entityName(view.proposed, view, prefixes));
  const readable = $derived(iriForm.mode === 'label' && !iriForm.raw);
  const share = $derived(view.shared ? view.agreeing / view.shared : null);
  const DECIDED = {
    accepted: { label: 'accepted', tone: 'ok' },
    rejected: { label: 'rejected', tone: '' },
    needsEvidence: { label: 'deferred', tone: 'warn' },
  } as const;
  const SIGN = { same: '=', different: '≠', partial: '·' } as const;
  const WORDS = {
    same: 'The entities agree',
    different: 'The entities differ',
    partial: 'Not every entity states this',
  } as const;
  const current = $derived(match.decision?.disposition);
</script>

<article class="match panel" aria-label="Possible match: {title}">
  <header>
    <div class="names">
      <h3>{title}</h3>
      {#each view.aliases as alias (alias)}<span class="badge">{alias}</span>{/each}
    </div>
    {#if current}<span class="badge {DECIDED[current].tone}">{DECIDED[current].label}</span>{/if}
  </header>

  <p class="score">
    {#if share === null}
      <span class="faint">The entities state no attribute in common.</span>
    {:else}
      <span
        class="bar"
        role="meter"
        aria-label="Agreement of shared attributes"
        aria-valuemin="0"
        aria-valuemax={view.shared}
        aria-valuenow={view.agreeing}><span style:width="{share * 100}%"></span></span
      >
      <span>{view.agreeing} of {view.shared} shared attributes agree</span>
    {/if}
  </p>

  <div class="diff">
    <table>
      <thead>
        <tr>
          <th scope="col" class="tw:whitespace-nowrap">Attribute</th>
          {#each view.entities as e, i (e)}
            <th scope="col">
              <TermView term={{ type: 'uri', value: e }} {prefixes} labels={view.labels} {onopen} />
              {#if e === match.preferred}<span
                  class="badge info"
                  title="This proposal prefers the entity. The representative of a cluster also depends on its other accepted matches."
                  >proposed</span
                >{/if}
              {#if readable && view.labels.has(e)}<span class="id" title={e}
                  >{shorten(e, prefixes) ?? e}</span
                >{/if}
            </th>
          {/each}
          <th scope="col"><span class="sr">Agreement</span></th>
        </tr>
      </thead>
      <tbody>
        {#each view.attributes as row (row.p)}
          <tr class={row.agreement}>
            <th scope="row" title={row.p}>
              {#if readable}{predicateWords(`<${row.p}>`, prefixes)}{:else}<TermView
                  term={{ type: 'uri', value: row.p }}
                  {prefixes}
                />{/if}
            </th>
            {#each row.values as values, i (i)}
              <td>
                {#each values as v, j (j)}{#if j}{', '}{/if}<TermView
                    term={v}
                    {prefixes}
                    labels={view.labels}
                    {onopen}
                  />{:else}<span class="faint">not stated</span>{/each}
              </td>
            {/each}
            <td class="sign" title={WORDS[row.agreement]}
              ><span aria-hidden="true">{SIGN[row.agreement]}</span><span class="sr"
                >{WORDS[row.agreement]}</span
              ></td
            >
          </tr>
        {/each}
      </tbody>
    </table>
  </div>

  {#if error}<div class="error-box" role="alert">{error}</div>{/if}

  <div class="actions" role="group" aria-label="Decide {title}">
    <button
      class="btn primary sm"
      disabled={!canWrite || busy !== null || current === 'accepted'}
      title="Accept this proposal, which joins the entities and whatever else accepted matches connect to them"
      onclick={() => ondecide('accepted')}
      >{#if busy === 'accepted'}<span class="spinner"></span>{/if}Accept match</button
    >
    <button
      class="btn sm"
      disabled={!canWrite || busy !== null || current === 'rejected'}
      title="Reject this proposal. Other accepted matches can still join the entities."
      onclick={() => ondecide('rejected')}
      >{#if busy === 'rejected'}<span class="spinner"></span>{/if}Reject match</button
    >
    <button
      class="btn ghost sm"
      disabled={!canWrite || busy !== null || current === 'needsEvidence'}
      title="Record that the match needs more evidence"
      onclick={() => ondecide('needsEvidence')}
      >{#if busy === 'needsEvidence'}<span class="spinner"></span>{/if}Defer</button
    >
    {#if match.by}<span class="by faint">Proposed by {principalName(match.by)}</span>{/if}
  </div>

  <RdfDisclosure summary="Underlying RDF links & evidence" rdf={matchRdf(match, view, prefixes)}>
    <p class="note">
      {view.links.length
        ? 'The data already links these entities.'
        : 'No owl:sameAs or skos:exactMatch link between these entities was found.'}
      Accepting records a reviewed decision about this proposal and does not assert owl:sameAs.
    </p>
  </RdfDisclosure>
</article>

<style>
  .match {
    display: grid;
    gap: var(--sp-3);
    min-width: 0;
    padding: var(--sp-3) var(--sp-4);
  }
  header,
  .names,
  .actions,
  .score {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-1-5);
  }
  header {
    justify-content: space-between;
  }
  h3 {
    margin: 0 var(--sp-1) 0 0;
    font-size: var(--fs-md);
    overflow-wrap: anywhere;
  }
  .score,
  .note {
    margin: 0;
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  .score {
    gap: var(--sp-2);
  }
  .bar {
    width: 72px;
    height: 4px;
    overflow: hidden;
    border-radius: var(--r-pill);
    background: var(--surface-3);
  }
  .bar > span {
    display: block;
    height: 100%;
    background: var(--ok);
  }
  .diff {
    overflow-x: auto;
  }
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--fs-sm);
  }
  th,
  td {
    padding: var(--sp-1) var(--sp-3) var(--sp-1) 0;
    border-bottom: 1px solid var(--border);
    text-align: left;
    vertical-align: top;
    overflow-wrap: anywhere;
  }
  tbody tr:last-child > * {
    border-bottom: 0;
  }
  th {
    font-weight: 500;
    color: var(--text-2);
  }
  .id {
    display: block;
    color: var(--text-3);
    font-size: var(--fs-xs);
    font-weight: 400;
  }
  .sign {
    width: 1%;
    padding-right: 0;
    color: var(--text-3);
    text-align: center;
  }
  .same .sign {
    color: var(--ok);
  }
  .different .sign {
    color: var(--warn);
    font-weight: 700;
  }
  .by {
    margin-left: auto;
    font-size: var(--fs-xs);
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
</style>
