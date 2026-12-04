<script lang="ts">
  // Shared modal for renaming an entity or SKOS resource IRI across every triple in a graph.
  import Modal from './Modal.svelte';

  let {
    open = $bindable(false),
    title,
    formId,
    value = $bindable(''),
    problem = null,
    onsubmit,
  }: {
    open?: boolean;
    title: string;
    formId: string;
    value?: string;
    problem?: string | null;
    onsubmit: () => void | Promise<void>;
  } = $props();
</script>

<Modal bind:open {title} width={560}>
  <form
    id={formId}
    class="dialog-form"
    onsubmit={(e) => {
      e.preventDefault();
      void onsubmit();
    }}
  >
    <p class="muted">
      The rename replaces the IRI in every triple of the graph, as subject, predicate or object, in
      one commit. It renames nothing when the graph already uses the new IRI.
    </p>
    <label class="f">
      <span>New IRI</span>
      <!-- svelte-ignore a11y_autofocus -->
      <input class="input mono" bind:value autofocus />
    </label>
    {#if problem}<p class="problem" role="alert">{problem}</p>{/if}
  </form>
  {#snippet actions()}
    <button class="btn" onclick={() => (open = false)}>Cancel</button>
    <button class="btn primary" type="submit" form={formId}>Preview</button>
  {/snippet}
</Modal>

<style>
  .dialog-form {
    display: grid;
    gap: 10px;
  }
  .f {
    display: grid;
    gap: 3px;
    font-size: var(--fs-sm);
    color: var(--text-2);
    min-width: 0;
  }
  .problem {
    color: var(--danger);
    font-size: var(--fs-sm);
  }
</style>
