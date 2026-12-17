<script lang="ts">
  import { fmtInt } from '$lib/format';
  let {
    label,
    query = $bindable(),
    requested = $bindable(),
    result,
  }: {
    label: string;
    query: string;
    requested: number;
    result: { page: number; last: number; start: number; total: number; rows: readonly unknown[] };
  } = $props();
</script>

<div class="controls">
  <input
    class="input sm"
    type="search"
    aria-label={label}
    placeholder={label}
    bind:value={query}
    oninput={() => (requested = 0)}
  />
  <span aria-live="polite"
    >{result.total
      ? fmtInt(result.start + 1) + '–' + fmtInt(result.start + result.rows.length)
      : '0'} of {fmtInt(result.total)}</span
  >
  {#if result.last}
    <button class="btn sm" disabled={!result.page} onclick={() => (requested = result.page - 1)}
      >Previous page</button
    >
    <button
      class="btn sm"
      disabled={result.page === result.last}
      onclick={() => (requested = result.page + 1)}>Next page</button
    >
  {/if}
</div>

<style>
  .controls {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    align-items: center;
    padding: 8px;
  }
  input {
    width: min(100%, 18rem);
  }
</style>
