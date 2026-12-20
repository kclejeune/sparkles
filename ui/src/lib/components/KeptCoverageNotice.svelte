<script lang="ts">
  import {
    keptCapabilitiesOf,
    keptCoverageSummary,
    readKeptClassification,
    validateKeptSelection,
    type KeptClassification,
    type KeptEntityKind,
  } from '$lib/classification-read';
  import KeptRelations from './KeptRelations.svelte';
  import type { InferredPins } from '$lib/inferred-read';

  let {
    target,
    graph,
    imports,
    mode = 'lenient',
    commit,
    kind,
    pins,
    revision,
    iri,
    onopen,
  }: {
    target: string;
    graph: string | null;
    imports: boolean;
    mode?: 'lenient' | 'strict';
    commit: number | null;
    kind?: KeptEntityKind;
    pins?: InferredPins;
    revision: number;
    iri?: string;
    onopen?: (iri: string) => void;
  } = $props();
  let reply = $state<KeptClassification | null>(null);
  let failed = $state(false);

  const caps = $derived(reply?.status === 'available' ? keptCapabilitiesOf(reply.result) : null);
  const scopeLabels = $derived.by(() => {
    if (!caps || (!caps.objectProperties && !caps.dataProperties && !caps.namedIndividuals))
      return [] as string[];
    const list: string[] = [];
    if (caps.namedClasses) list.push('Classes');
    if (caps.objectProperties) list.push('Object properties');
    if (caps.dataProperties) list.push('Data properties');
    if (caps.namedIndividuals) list.push('Individuals');
    return list;
  });

  $effect(() => {
    const view = {
      target,
      selection: { graph, imports },
      commit,
      mode,
      languages: [],
    };
    const assertions = kind === 'NamedIndividual';
    const resultId = assertions ? pins?.assertionsId : pins?.classificationId;
    void revision;
    reply = null;
    failed = false;
    if (view.commit == null) return;
    const scope = { ...view, commit: view.commit };
    const controller = new AbortController();
    void readKeptClassification(scope, { resultId, assertions }, controller.signal)
      .then((answer) => {
        if (controller.signal.aborted) return;
        validateKeptSelection(answer, scope, { assertions });
        if (
          answer.status === 'available' &&
          answer.result &&
          pins &&
          !pins.acceptClassification(answer.result.resultId, assertions)
        )
          throw new Error('The selected classification changed.');
        if (resultId && answer.result && answer.result.resultId !== resultId)
          throw new Error('The kept read changed its selected result pin.');
        reply = answer;
      })
      .catch(() => {
        if (!controller.signal.aborted) failed = true;
      });
    return () => controller.abort();
  });
</script>

{#if reply}
  <div class="kept-coverage">
    <p class="faint">
      {keptCoverageSummary(reply)}
      Materialized facts appear separately when available.
    </p>
    {#if scopeLabels.length}
      <div class="coverage-badges" aria-label="Kept classification scopes">
        {#each scopeLabels as scopeLabel (scopeLabel)}
          <span class="scope-badge">{scopeLabel}</span>
        {/each}
        {#if caps && caps.justifications !== 'unavailable'}
          <span class="scope-badge">
            {caps.justifications === 'available' ? 'Justifications' : 'Partial justifications'}
          </span>
        {/if}
      </div>
    {/if}
    {#if reply.status === 'available' && reply.result && reply.outcome?.consistency !== 'inconsistent' && commit != null && kind && kind !== 'Class' && (kind === 'NamedIndividual' ? caps?.namedIndividuals : kind === 'ObjectProperty' ? caps?.objectProperties : caps?.dataProperties)}
      {@const view = { target, selection: { graph, imports }, mode, commit, languages: [] }}
      {@const prefix = kind === 'ObjectProperty' ? 'object' : 'data'}
      {#key JSON.stringify([view, kind, iri, reply.result.resultId, revision])}
        <strong>Kept classification · commit {commit}</strong>
        {#if reply.outcome?.partial || !reply.outcome?.complete}<p>
            These results can omit inferences.
          </p>{/if}
        {#if kind === 'NamedIndividual'}
          <KeptRelations
            {view}
            source={reply.result}
            part={iri ? 'types' : 'typeRoots'}
            about={iri}
            {onopen}
          />
        {:else if iri}
          <KeptRelations
            {view}
            source={reply.result}
            part={`${prefix}Parents`}
            about={iri}
            {onopen}
          />
          <KeptRelations
            {view}
            source={reply.result}
            part={`${prefix}Equivalents`}
            about={iri}
            {onopen}
          />
        {:else}
          <KeptRelations {view} source={reply.result} part={`${prefix}Roots`} {onopen} />
        {/if}
      {/key}
    {/if}
  </div>
{:else if failed}
  <p class="faint">
    Could not read kept classification availability. Materialized reads use their own source.
  </p>
{/if}

<style>
  .kept-coverage {
    display: grid;
    gap: 4px;
  }
  .kept-coverage p {
    margin: 0;
  }
  .coverage-badges {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .scope-badge {
    font-size: var(--fs-xs, 0.72rem);
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--surface-2, var(--hover));
    color: var(--text-2);
  }
</style>
