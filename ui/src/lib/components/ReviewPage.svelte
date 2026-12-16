<script lang="ts" generics="T">
  import type { Snippet } from 'svelte';
  let {
    items,
    label,
    children,
  }: { items: readonly T[]; label: string; children: Snippet<[readonly T[]]> } = $props();
  const limit = 50;
  let offset = $state(0);
  $effect(() => {
    void items;
    offset = 0;
  });
</script>

{#if items.length > limit}
  <nav aria-label={label}>
    <button class="btn xs" disabled={!offset} onclick={() => (offset -= limit)}>Previous</button>
    <span role="status"
      >{offset + 1}–{Math.min(offset + limit, items.length)} of {items.length}</span
    >
    <button
      class="btn xs"
      disabled={offset + limit >= items.length}
      onclick={() => (offset += limit)}>Next</button
    >
  </nav>
{/if}
{@render children(items.slice(offset, offset + limit))}

<style>
  nav {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
</style>
