<script lang="ts">
  import { onDestroy } from 'svelte';
  import * as api from '$lib/api';
  import { JustificationPanelState } from '$lib/justification-panel.svelte';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import { iriForm } from '$lib/iri-form.svelte';
  import { termShort } from '$lib/proof-flow';
  import { namer, type ProofSyntax } from '$lib/proof-text';
  import ProofFact from './ProofFact.svelte';
  import ProofFlowDiagram from './ProofFlowDiagram.svelte';
  import SyntaxToggle from './SyntaxToggle.svelte';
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
    stale,
    commitsSince,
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
    /** Freshness of inferences used by the parent report (true: stale, null: unknown). */
    stale?: boolean | null;
    /** Commits since the materialized inferences were computed, when stale. */
    commitsSince?: number | null;
    onopen?: (iri: string) => void;
    /** Automatically request justifications when opened (used by WhyDrawer). */
    autoStart?: boolean;
  } = $props();
  const search = new JustificationPanelState();
  /** The syntax chosen here. Until then the panel follows the page's Raw RDF switch. */
  let chosen = $state<ProofSyntax | null>(null);
  let view = $state<'list' | 'flow'>('list');
  const syntax = $derived<ProofSyntax>(chosen ?? (iriForm.raw ? 'raw' : 'plain'));
  const targetMeta = $derived.by(() => {
    if (classIri) {
      const label = displayIri(classIri, prefixes);
      return {
        targetLabel: `⊥ ${label}`,
        targetBadge: '⊥ unsatisfiable',
        targetIri: classIri,
      };
    }
    if (finding) {
      return {
        targetLabel: `${finding.check} at ${termShort(finding.focus, prefixes)}`,
        targetBadge: '✗ finding',
        targetIri: finding.focus.type === 'uri' ? finding.focus.value : undefined,
      };
    }
    return {
      targetLabel: 'Entailed finding',
      targetBadge: '⊥ finding',
      targetIri: undefined,
    };
  });
  const asTriple = ({ triple: [s, p, o] }: api.SupportFact) => ({ s, p, o });
  const name = $derived(
    namer(
      search.results.flatMap((r) => r.facts.map(asTriple)),
      prefixes,
    ),
  );
  /** One line for a support: what it needs and that nothing in it can be left out. */
  const summary = (facts: api.SupportFact[]) => {
    const schema = facts.filter((f) => f.role === 'schema').length;
    const data = facts.length - schema;
    const count = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;
    const parts = [
      ...(schema ? [count(schema, 'schema axiom', 'schema axioms')] : []),
      ...(data ? [count(data, 'data assertion', 'data assertions')] : []),
    ];
    return facts.length === 1
      ? `It follows from ${parts[0]}.`
      : `It follows from ${parts.join(' and ')} together, and each one is needed.`;
  };
  onDestroy(() => search.destroy());
  $effect(() => {
    search.sync({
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
      onclick={() => void search.justify()}
      disabled={search.busy}
      >{search.busy
        ? 'Searching…'
        : search.results.length
          ? 'Find alternatives'
          : 'Find a justification'}</button
    >
  </div>
  {#if scopeNotice}<p class="faint scope-notice">{scopeNotice}</p>{/if}
  {#if search.error}<p class="error-box">{search.error}</p>{/if}
  {#if search.results.length}
    <div class="controls">
      {#if search.results.some((r) => r.facts.length)}<SyntaxToggle
          bind:value={() => syntax, (s) => (chosen = s)}
        />{/if}
      <div
        class="segmented"
        aria-label="Justification view"
        data-testid="justification-view-toggle"
      >
        <button type="button" aria-pressed={view === 'list'} onclick={() => (view = 'list')}
          >List</button
        >
        <button type="button" aria-pressed={view === 'flow'} onclick={() => (view = 'flow')}
          >Flow</button
        >
      </div>
    </div>
  {/if}
  {#each search.results as support, i (i)}
    <section aria-label={`Justification ${i + 1}`}>
      <h4>Justification {i + 1}</h4>
      {#if !support.facts.length}<p class="faint">
          The rule program entails this without asserted facts.
        </p>{:else}<p>{summary(support.facts)}</p>{/if}
      {#if view === 'flow'}
        <ProofFlowDiagram
          justification={{
            facts: support.facts,
            incomplete: search.complete === false,
            stale,
            commitsSince,
            ...targetMeta,
          }}
          {syntax}
          {prefixes}
          {onopen}
        />
      {:else}
        {#each ['schema', 'assertion'] as role (role)}
          {@const facts = support.facts.filter((fact) => fact.role === role)}
          {#if facts.length}<h5>{role === 'schema' ? 'Schema axioms' : 'Data assertions'}</h5>
            <ul>
              {#each facts as fact, j (j)}<li>
                  <ProofFact triple={asTriple(fact)} {syntax} {name} {prefixes} {onopen} /><span
                    class="faint"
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
      {/if}
    </section>
  {/each}
  {#if search.complete === false}<p class="faint">
      The search is incomplete. Other justifications may exist.
    </p>{:else if search.complete && !search.results.length}<p class="faint">
      No asserted support for this finding was found under the current program.
    </p>{/if}
</div>

<style>
  .supports {
    display: grid;
    justify-items: start;
    gap: 10px;
    padding: 10px;
  }
  p {
    margin: 0;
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
  .controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  h5 {
    color: var(--text-2);
  }
</style>
