<script lang="ts">
  import { axiomOp, type OnEdit } from '$lib/browse-edit';
  import { structuredAxiom } from './structured';
  let {
    iri,
    kind,
    readonly,
    onedit,
  }: { iri: string; kind: string; readonly: boolean; onedit: OnEdit } = $props();
  const empty = () => ({
    properties: '',
    dataProperties: '',
    property: '',
    value: '',
    literal: false,
    negative: false,
    lang: '',
    datatype: '',
  });
  let draft = $state(empty());
  const label = $derived(
    kind === 'Class' ? 'key' : kind === 'ObjectProperty' ? 'property chain' : 'property assertion',
  );
  let problem = $state('');
  function submit() {
    if (readonly) return;
    try {
      const axiom = structuredAxiom(kind, iri, draft);
      problem = '';
      const before = JSON.stringify(draft);
      onedit(axiomOp(axiom, false), 'Add ' + label, () => {
        if (before === JSON.stringify(draft)) draft = empty();
      });
    } catch (e) {
      problem = (e as Error).message;
    }
  }
</script>

{#if ['Class', 'NamedIndividual', 'ObjectProperty'].includes(kind)}
  <details>
    <summary>Add {label}</summary>
    <form
      data-edit-form
      data-dirty={JSON.stringify(draft) !== JSON.stringify(empty())}
      onsubmit={(e) => {
        e.preventDefault();
        submit();
      }}
    >
      <fieldset disabled={readonly}>
        {#if kind === 'NamedIndividual'}
          <label>Property IRI<input class="input" required bind:value={draft.property} /></label>
          <label><input type="checkbox" bind:checked={draft.negative} /> Negative assertion</label>
          <label><input type="checkbox" bind:checked={draft.literal} /> Data property</label>
          <label
            >{draft.literal ? 'Literal' : 'Target individual IRI'}<input
              class="input"
              required={!draft.literal}
              bind:value={draft.value}
            /></label
          >
          {#if draft.literal}
            <label>Language<input class="input" bind:value={draft.lang} /></label>
            <label>Datatype IRI<input class="input" bind:value={draft.datatype} /></label>
          {/if}
        {:else}
          <label
            >{kind === 'Class' ? 'Object property IRIs' : 'Property IRIs in chain order'}, one per
            line<textarea class="input" rows="3" bind:value={draft.properties}></textarea></label
          >
          {#if kind === 'Class'}<label
              >Data property IRIs, one per line<textarea
                class="input"
                rows="3"
                bind:value={draft.dataProperties}></textarea></label
            >{/if}
        {/if}
        {#if problem}<p class="error-box" role="alert">{problem}</p>{/if}
        <button data-preview class="btn sm">Preview {label}</button>
      </fieldset>
    </form>
  </details>
{/if}

<style>
  fieldset {
    display: grid;
    gap: var(--sp-2);
    min-width: 0;
    border: 0;
    padding: var(--sp-2) 0;
  }
  label {
    min-width: 0;
  }
  textarea {
    height: auto;
  }
  button {
    justify-self: start;
  }
</style>
