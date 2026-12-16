<script lang="ts" generics="T">
  import type { Snippet } from 'svelte';
  import { filterFindings } from '$lib/validation-queue';
  import ReviewPage from './ReviewPage.svelte';
  let {
    items,
    text,
    label,
    total = items.length,
    children,
    summary,
  }: {
    items: readonly T[];
    text: (row: T) => string;
    label: string;
    total?: number;
    summary?: Snippet<[number, number]>;
    children: Snippet<[readonly T[]]>;
  } = $props();
  let query = $state('');
  const filtered = $derived(filterFindings(items, text, query));
</script>

<div class="queue-controls">
  <input
    class="input sm"
    type="search"
    aria-label={'Filter ' + label}
    placeholder="Filter by focus, shape or message"
    bind:value={query}
  />
  {#if summary}{@render summary(filtered.length, total)}{:else}
    <span class="small faint" role="status">{filtered.length} matching of {total} total</span>
  {/if}
</div>
<ReviewPage items={filtered} {label} {children} />

<style>
  .queue-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    margin-block: 8px;
  }
  input {
    max-width: 100%;
    min-width: 0;
    width: 18rem;
  }
</style>
