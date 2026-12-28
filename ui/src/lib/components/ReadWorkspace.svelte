<script lang="ts">
  import { page } from '$app/state';
  import type { Snippet } from 'svelte';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { branchParam } from '$lib/branches';
  import { branchAccess } from '$lib/workbench/access.svelte';

  let { children }: { children: Snippet } = $props();
  const name = $derived(page.url.searchParams.get('ds') || app.current);
  const access = branchAccess(
    () => name ?? '',
    () => (auth.serverAdmin ? null : branchParam(page.url.searchParams.get('branch'))),
  );
</script>

<!-- A workspace owns its results, including hidden tabs and graph caches. Retiring the
     whole view also stops its streams and pollers while the reader backs off. -->
{#if auth.error}
  <p role="alert">Could not check access. {auth.error}</p>
  <button class="btn" disabled={auth.rechecking} onclick={() => auth.load()}>Retry</button>
{:else if !auth.reader || !access.confirmed}
  <p role="status">Waiting to check access…</p>
{:else if !access.known}
  <p role="alert">Could not check branch access.</p>
  <button class="btn" onclick={() => access.retry()}>Retry</button>
{:else if name && !access.can('read')}
  <p role="alert">No read access to this dataset. Choose another dataset.</p>
{:else}
  {#key auth.who}
    {@render children()}
  {/key}
{/if}
