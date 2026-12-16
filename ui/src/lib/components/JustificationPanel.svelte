<script lang="ts">
  import { onDestroy } from 'svelte';
  import * as api from '$lib/api';
  import { JustificationPanelState } from '$lib/justification-panel.svelte';
  import type { PrefixMap } from '$lib/rdf';
  import TermView from './TermView.svelte';
  let {
    ds,
    finding,
    commit,
    prefixes,
    initial,
    initials,
    initialComplete,
    onremove,
    classIri,
    profile,
    inputs,
    scopeNotice,
    onopen,
    autoStart = false,
  }: {
    ds: string;
    finding?: api.DiagnosticFinding;
    commit: number;
    prefixes: PrefixMap;
    initial?: api.Justification | null;
    initials?: api.Justification[];
    initialComplete?: boolean;
    onremove?: (fact: api.SupportFact) => void;
    classIri?: string;
    profile?: string;
    inputs?: api.JustificationInputs;
    /** Optional inline note clarifying reasoning profile or graph scope for justification. */
    scopeNotice?: string;
    onopen?: (iri: string) => void;
    /** Automatically request justifications when opened (used by WhyDrawer). */
    autoStart?: boolean;
  } = $props();
  const state = new JustificationPanelState();
  onDestroy(() => state.destroy());
  $effect(() => {
    state.sync({
      ds,
      finding,
      commit,
      initial,
      initials,
      initialComplete,
      classIri,
      profile,
      inputs,
      autoStart,
    });
  });
</script>

<div class="supports">
  <div class="row">
    <strong>Minimal asserted supports · commit {commit}</strong><button
      class="btn ghost sm"
      onclick={() => void state.justify()}
      disabled={state.busy}
      >{state.busy
        ? 'Searching…'
        : state.results.length
          ? 'Find alternatives'
          : 'Find a justification'}</button
    >
  </div>
  {#if scopeNotice}<p class="faint scope-notice">{scopeNotice}</p>{/if}
  {#if state.error}<p class="error-box">{state.error}</p>{/if}
  {#each state.results as support, i (i)}
    <section aria-label={`Justification ${i + 1}`}>
      <h4>Justification {i + 1}</h4>
      {#if !support.facts.length}<p class="faint">
          The rule program entails this without asserted facts.
        </p>{/if}
      {#each ['schema', 'assertion'] as role (role)}
        {@const facts = support.facts.filter((fact) => fact.role === role)}
        {#if facts.length}<h5>{role === 'schema' ? 'Schema axioms' : 'Data assertions'}</h5>
          <ul>
            {#each facts as fact, j (j)}<li>
                <span class="mono"
                  >{#each fact.triple as term, k (k)}<TermView
                      {term}
                      {prefixes}
                      {onopen}
                    />{' '}{/each}</span
                ><span class="faint"
                  >in {#if fact.graph === 'default'}default graph{:else}<TermView
                      term={fact.graph}
                      {prefixes}
                      {onopen}
                    />{/if}</span
                >{#if onremove}<button class="btn ghost sm" onclick={() => onremove?.(fact)}
                    >Remove on a branch</button
                  >{/if}
              </li>{/each}
          </ul>{/if}
      {/each}
    </section>
  {/each}
  {#if state.complete === false}<p class="faint">
      The search is incomplete. Other justifications may exist.
    </p>{:else if state.complete && !state.results.length}<p class="faint">
      No asserted support for this finding was found under the current program.
    </p>{/if}
</div>

<style>
  .supports {
    display: grid;
    gap: 10px;
    padding: 10px;
  }
  ul {
    list-style: none;
    padding: 0;
  }
  li {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
    margin: 6px 0;
  }
  h5 {
    color: var(--text-2);
  }
</style>
