<script lang="ts" generics="T">
  import type { Snippet } from 'svelte';
  import { listWindow } from '$lib/list-window';
  let {
    rows,
    size,
    label,
    children,
  }: { rows: T[]; size: number; label: string; children: Snippet<[readonly T[]]> } = $props();
  let requested = $state(0);
  const result = $derived(listWindow(rows, '', requested, size, String));
</script>

{@render children(result.rows)}
{#if result.last}
  <div role="group" aria-label={label}>
    <button class="btn sm" disabled={!result.page} onclick={() => (requested = result.page - 1)}
      >Previous</button
    >
    {result.start + 1}–{result.start + result.rows.length} of {result.total}
    <button
      class="btn sm"
      disabled={result.page === result.last}
      onclick={() => (requested = result.page + 1)}>Next</button
    >
  </div>
{/if}
