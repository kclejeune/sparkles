<script lang="ts">
  // The fields of an immutable version: its name and its files with their pinned digests.
  import { emptyDistribution, type VersionDraft } from '$lib/sources';
  let { draft = $bindable(), admin }: { draft: VersionDraft; admin: boolean } = $props();
</script>

<div class="two">
  <label class="field"
    >Version <input
      class="input mono"
      bind:value={draft.version}
      required
      maxlength={64}
      placeholder="2026-01-15"
    /></label
  >
  <label class="field">Issued <input class="input" type="date" bind:value={draft.issued} /></label>
</div>
{#each draft.distributions as d, i (i)}
  <fieldset>
    <legend>File {i + 1}</legend>
    <label class="field"
      >URL <input
        class="input mono"
        bind:value={d.url}
        placeholder="https://example.org/data.nt.gz"
      /></label
    >
    <label class="field"
      >SHA-256 <input
        class="input mono"
        bind:value={d.sha256}
        spellcheck="false"
        autocomplete="off"
      /></label
    >
    <div class="two">
      <label class="field"
        >Media type <input
          class="input mono"
          bind:value={d.mediaType}
          placeholder="application/n-triples"
        /></label
      >
      <label class="field"
        >Size in bytes <input class="input" inputmode="numeric" bind:value={d.byteSize} /></label
      >
    </div>
    {#if draft.distributions.length > 1}
      <button
        type="button"
        class="btn sm"
        onclick={() => (draft.distributions = draft.distributions.filter((_, j) => j !== i))}
        >Remove file {i + 1}</button
      >
    {/if}
  </fieldset>
{/each}
<div>
  <button
    type="button"
    class="btn sm"
    onclick={() => (draft.distributions = [...draft.distributions, emptyDistribution()])}
    >Add a file</button
  >
</div>
<label class="field"
  >Notes <textarea class="textarea" rows="2" bind:value={draft.notes}></textarea></label
>
<p class="faint">
  A load, a fetch and a promotion need the SHA-256 digest of every file. {admin
    ? 'S3 and file URLs also need a bucket or a root that the server allows.'
    : 'Files are read over HTTP or HTTPS without a credential.'}
</p>

<style>
  .two {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 12rem), 1fr));
    gap: var(--sp-3);
  }
  fieldset {
    display: grid;
    gap: var(--sp-3);
    min-width: 0;
    margin: 0;
    padding: var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
  }
  legend {
    padding: 0 var(--sp-1);
    font-size: var(--fs-sm);
    font-weight: 600;
  }
  p {
    margin: 0;
    font-size: var(--fs-sm);
  }
</style>
