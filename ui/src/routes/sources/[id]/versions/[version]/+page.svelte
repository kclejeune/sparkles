<script lang="ts">
  import { page } from '$app/state';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { versionOfSegment } from '$lib/routes';
  import { findVersion } from '$lib/sources';
  import NotFound from '$components/NotFound.svelte';
  import VersionDetail from '$components/sources/VersionDetail.svelte';

  const resource = $derived(sourceCatalog.find(page.params.id ?? ''));
  const version = $derived(
    resource && findVersion(resource, versionOfSegment(page.params.version ?? '')),
  );
</script>

{#if resource && version}
  {#key `${resource.id} ${version.version}`}<VersionDetail {resource} {version} />{/key}
{:else}
  <NotFound />
{/if}
