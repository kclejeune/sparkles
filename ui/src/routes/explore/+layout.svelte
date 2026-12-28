<script lang="ts">
  import { page } from '$app/state';
  import { app } from '$lib/app.svelte';
  import { branchParam } from '$lib/branches';
  import ReadWorkspace from '$components/ReadWorkspace.svelte';

  let { children } = $props();
</script>

<ReadWorkspace
  name={page.url.searchParams.get('ds') || app.current}
  branch={branchParam(page.url.searchParams.get('branch'))}
  {children}
/>
