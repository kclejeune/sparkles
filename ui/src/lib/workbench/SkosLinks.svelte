<script lang="ts">
  import type { ComponentProps } from 'svelte';
  import Links from '$components/SkosLinks.svelte';
  import Picker from './ConceptPicker.svelte';
  let { picker, onadd, ...props }: ComponentProps<typeof Links> = $props();
  let adding = $state(false);
</script>

<div class="relation">
  <Links {...props} />
  {#if !props.readonly && picker && onadd}
    <button
      class="btn ghost sm"
      aria-label={'Add ' + props.title.toLowerCase()}
      aria-expanded={adding}
      onclick={() => (adding = !adding)}>+ Add</button
    >
    {#if adding}
      <Picker
        {...picker}
        label={props.title}
        exclude={props.links.map((l) => l.iri)}
        onpick={(iri, label) => {
          adding = false;
          onadd?.(iri, label);
        }}
      />
    {/if}
  {/if}
</div>

<style>
  .relation {
    min-width: 0;
    margin-bottom: var(--sp-2);
  }
</style>
