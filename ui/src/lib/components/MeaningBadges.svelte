<script lang="ts">
  // What a commit changed in the meaning of the data. A data commit gets no badge.
  import { markText, type Mark } from '$lib/meaning-marks';

  let { mark }: { mark: Mark } = $props();
</script>

{#if mark.aspects.length}
  {#each mark.aspects as a (a)}
    <span class="badge inferred" title={markText(mark)}>{a}</span>
  {/each}
{:else if mark.unknown}
  <span
    class="badge asserted"
    title="The change log cannot tell whether this commit changed the ontology, the rules or the shapes"
    >not classified</span
  >
{/if}
