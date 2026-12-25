<script lang="ts">
  import type { DiagnosticFinding, EntailmentDiff, Term } from '$lib/api';
  import { fmtInt } from '$lib/format';
  import type { PrefixMap } from '$lib/rdf';
  import TermView from './TermView.svelte';
  let {
    diff,
    prefixes,
    onopen,
    onproof,
    onfinding,
    findingLabel = 'Why?',
  }: {
    diff: EntailmentDiff;
    prefixes: PrefixMap;
    onopen?: (iri: string) => void;
    /** Makes each row a button that asks for its proof, in place of links on its terms. */
    onproof?: (triple: [Term, Term, Term], change: 'gained' | 'lost', opener: HTMLElement) => void;
    /** Asks for the supports of a new finding. */
    onfinding?: (finding: DiagnosticFinding, opener: HTMLElement) => void;
    findingLabel?: string;
  } = $props();
</script>

<div class="entailments">
  <p>
    <strong>{fmtInt(diff.added)}</strong> inferred triple{diff.added === 1 ? '' : 's'} added,
    <strong>{fmtInt(diff.removed)}</strong> removed.
  </p>
  {#each [{ label: 'Added entailments', rows: diff.sample.added, sign: '+' }, { label: 'Removed entailments', rows: diff.sample.removed, sign: '−' }] as group (group.sign)}
    <section aria-label={group.label}>
      <h4>{group.label}</h4>
      {#if group.rows.length}
        <ul>
          {#each group.rows as triple, i (i)}<li class="mono">
              {#if onproof}<button
                  type="button"
                  class="proof"
                  onclick={(e) =>
                    onproof(triple, group.sign === '+' ? 'gained' : 'lost', e.currentTarget)}
                  ><span aria-hidden="true">{group.sign}</span>
                  {#each triple as term, j (j)}<TermView {term} {prefixes} />{' '}{/each}<span
                    class="why">Why?</span
                  ></button
                >{:else}
                <span aria-hidden="true">{group.sign}</span>
                {#each triple as term, j (j)}<TermView {term} {prefixes} {onopen} />{' '}{/each}
              {/if}
            </li>{/each}
        </ul>
      {:else}<p class="faint">None in this sample.</p>{/if}
    </section>
  {/each}
  {#if diff.sampleTruncated}<p class="faint">
      The triple samples are truncated. Counts cover every change.
    </p>{/if}
  {#if Object.keys(diff.byPredicate).length}
    <details>
      <summary>Changes by predicate</summary>
      <table class="data">
        <thead><tr><th>Predicate</th><th>Added</th><th>Removed</th></tr></thead><tbody
          >{#each Object.entries(diff.byPredicate) as [predicate, counts] (predicate)}<tr
              ><td><TermView term={{ type: 'uri', value: predicate }} {prefixes} {onopen} /></td><td
                >{fmtInt(counts.added)}</td
              ><td>{fmtInt(counts.removed)}</td></tr
            >{/each}</tbody
        >
      </table>
    </details>
  {/if}
  {#if Object.keys(diff.byClass).length}
    <details>
      <summary>Changes by class</summary>
      <table class="data">
        <thead><tr><th>Class</th><th>Added</th><th>Removed</th></tr></thead><tbody
          >{#each Object.entries(diff.byClass) as [classIri, counts] (classIri)}<tr
              ><td><TermView term={{ type: 'uri', value: classIri }} {prefixes} {onopen} /></td><td
                >{fmtInt(counts.added)}</td
              ><td>{fmtInt(counts.removed)}</td></tr
            >{/each}</tbody
        >
      </table>
    </details>
  {/if}
  {#if diff.newFindings.length}<section>
      <h4>New diagnostic findings</h4>
      <ul>
        {#each diff.newFindings as finding, i (i)}<li>
            <span class="badge danger">{finding.check}</span>
            <TermView term={finding.focus} {prefixes} {onopen} />
            {finding.message}
            {#if onfinding}<button
                type="button"
                class="btn ghost sm"
                onclick={(e) => onfinding(finding, e.currentTarget)}>{findingLabel}</button
              >{/if}
          </li>{/each}
      </ul>
    </section>{/if}
  {#if !diff.findingsComplete}<p class="faint">The new-finding check is incomplete.</p>{/if}
  {#each diff.warnings as warning (warning)}<p class="faint">{warning}</p>{/each}
</div>

<style>
  .entailments {
    display: grid;
    gap: 12px;
  }
  h4 {
    margin-bottom: 6px;
  }
  ul {
    list-style: none;
    padding: 0;
    display: grid;
    gap: 5px;
  }
  li {
    overflow-wrap: anywhere;
  }
  .proof {
    all: unset;
    box-sizing: border-box;
    width: 100%;
    min-height: var(--target-size);
    padding: 2px 6px;
    border-radius: var(--r-sm);
    cursor: pointer;
  }
  .proof:hover {
    background: var(--surface-2);
  }
  .proof:focus-visible {
    box-shadow: var(--focus);
  }
  .why {
    color: var(--iri);
    font-family: var(--font-ui);
    font-size: var(--fs-sm);
  }
  details > summary {
    cursor: pointer;
  }
</style>
