<script lang="ts">
  // The gate of every page about a source. Nothing below it renders, and so nothing asks about
  // a source, until the capability probe has shown the caller a catalog. When a grant change
  // hides the catalog, the pages unmount, which stops their polls.
  import { onMount, untrack } from 'svelte';
  import { auth } from '$lib/auth.svelte';
  import { followSourceTasks } from '$lib/source-tasks.svelte';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import NotFound from '$components/NotFound.svelte';

  let { children } = $props();
  $effect(() => {
    // the feed's current list is no reason to subscribe again
    if (sourceCatalog.visible) return untrack(followSourceTasks);
  });
  // a grant given since the last probe shows on the first visit
  onMount(() => {
    if (sourceCatalog.phase === 'hidden') void sourceCatalog.refresh();
  });
</script>

{#if sourceCatalog.visible}
  {@render children()}
{:else if sourceCatalog.phase === 'hidden'}
  <NotFound />
{:else if auth.error !== null || sourceCatalog.phase === 'failed'}
  <div class="page-container">
    <div class="error-box" role="alert">
      <strong>Could not check your access.</strong>
      {auth.error ?? sourceCatalog.error}
      <button
        class="btn sm"
        disabled={auth.rechecking}
        onclick={() => (auth.error !== null ? auth.load() : sourceCatalog.refresh())}>Retry</button
      >
    </div>
  </div>
{:else}
  <div class="page-container">
    <p class="faint" role="status"><span class="spinner"></span> Loading…</p>
  </div>
{/if}
