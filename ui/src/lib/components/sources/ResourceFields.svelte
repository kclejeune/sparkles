<script lang="ts">
  // The descriptive fields of a resource, for registration and editing.
  import type { ResourceDraft } from '$lib/sources';
  let { draft = $bindable() }: { draft: ResourceDraft } = $props();
</script>

<label class="field"
  >Title <input class="input" bind:value={draft.title} required maxlength={512} /></label
>
<label class="field"
  >Description <textarea class="textarea" rows="2" bind:value={draft.description}></textarea></label
>
<div class="two">
  <label class="field"
    >Homepage <input class="input mono" type="url" bind:value={draft.homepage} /></label
  >
  <label class="field">Attribution <input class="input" bind:value={draft.attribution} /></label>
  <label class="field"
    >SPDX licence <input
      class="input mono"
      bind:value={draft.license}
      placeholder="CC-BY-4.0"
    /></label
  >
  <label class="field"
    >Licence class
    <select class="select" bind:value={draft.licenseClass}>
      <option value="">From the licence</option>
      <option value="open">Open</option>
      <option value="attribution">Attribution</option>
      <option value="share-alike">Share-alike</option>
      <option value="restricted">Restricted</option>
    </select></label
  >
  <label class="field"
    >Licence page <input class="input mono" type="url" bind:value={draft.licenseUrl} /></label
  >
</div>

<style>
  .two {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 12rem), 1fr));
    gap: var(--sp-3);
  }
</style>
