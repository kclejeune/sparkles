<script lang="ts">
  // What the validation overlay of the schema diagram says about one class: its declared
  // constraints beside the observed values, or the results on its instances.
  import { fmtInt } from '$lib/format';
  import type { Check } from '$lib/schema-overlay';
  import { groupResults, PANEL_LIMIT, type VResult } from '$lib/validation-overlay';
  import { displayTerm } from '$lib/rdf';

  let {
    cls,
    name,
    checks = null,
    results = null,
  }: {
    /** The class, as the diagram names it. */
    cls: string;
    name: (iri: string) => string;
    checks?: readonly Check[] | null;
    results?: readonly VResult[] | null;
  } = $props();

  const MARK = { agrees: '✓', differs: '⚠', unknown: '' };
  const WORD = { agrees: 'agrees', differs: 'differs', unknown: 'not compared' };
  const groups = $derived(results ? groupResults(results.slice(0, PANEL_LIMIT)) : []);
</script>

{#if checks}
  <section aria-label="Declared constraints of {cls}">
    <h3>Declared constraints of {cls}</h3>
    {#if checks.length}
      <div class="table-scroll">
        <table class="data">
          <thead
            ><tr
              ><th>Property</th><th>Declared</th><th>Observed values</th><th>Comparison</th><th
                >Enforcement</th
              ></tr
            ></thead
          >
          <tbody>
            {#each checks as c, i (i)}
              <tr>
                <td>{c.inverse ? '^' : ''}{name(c.path)}</td>
                <td>{c.declared}</td>
                <td>{c.observed ?? 'not observed'}</td>
                <td class:warn-text={c.state === 'differs'}
                  >{MARK[c.state]}
                  {c.reasons.length ? c.reasons.join('; ') : WORD[c.state]}</td
                >
                <td class="faint">{c.enforcement}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}<p class="muted">The write-time shapes declare nothing for this class.</p>{/if}
  </section>
{:else if results}
  <section aria-label="Validation results of {cls}">
    <h3>Results on instances of {cls}</h3>
    {#if results.length > PANEL_LIMIT}<p class="muted">
        The list shows the first {fmtInt(PANEL_LIMIT)} of {fmtInt(results.length)} results.
      </p>{/if}
    {#each groups as g (`${g.shape} ${g.kind}`)}
      <h4>{g.shape.startsWith('_:') ? g.shape : name(g.shape)}, {g.kind}</h4>
      <ul>
        {#each g.results as r, i (i)}
          <li>
            {r.severity}: {displayTerm(r.focus, {}, name)}{r.messages.length
              ? `, ${r.messages.join('; ')}`
              : ''}
          </li>
        {/each}
      </ul>
    {:else}<p class="muted">No result names an instance of this class.</p>{/each}
  </section>
{/if}

<style>
  h3,
  h4 {
    margin: var(--sp-2) 0;
  }
  ul {
    margin: 0;
  }
</style>
