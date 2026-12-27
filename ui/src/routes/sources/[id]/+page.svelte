<script lang="ts">
  import { page } from '$app/state';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import NotFound from '$components/NotFound.svelte';
  import SourceDetail from '$components/sources/SourceDetail.svelte';

  const id = $derived(page.params.id ?? '');
  const resource = $derived(sourceCatalog.find(id));
</script>

{#if resource}
  {#key id}<SourceDetail {resource} />{/key}
{:else}
  <NotFound />
{/if}
