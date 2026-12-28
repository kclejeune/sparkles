<script lang="ts">
  import { onDestroy } from 'svelte';
  import { page } from '$app/state';
  import { app } from '$lib/app.svelte';
  import { branchParam } from '$lib/branches';
  import ReadWorkspace from '$components/ReadWorkspace.svelte';
  import { queryLink, setQueryScope } from './scope';

  let { children } = $props();

  // Until Query can mount, check the destination in the link. After it takes
  // that link, follow the live selectors, including a handoff with no URL scope.
  const scoped =
    page.url.hash ||
    ['ds', 'branch', 'at', 'from', 'against'].some((key) => page.url.searchParams.has(key));
  let applied = $state.raw<typeof page.url | undefined>(scoped ? undefined : page.url);
  const params = $derived(page.url.searchParams);
  const incoming = $derived(page.url !== applied);
  const link = $derived(incoming ? queryLink(page.url.hash) : null);
  const handoff = $derived(link instanceof Error ? null : link);
  const name = $derived(handoff?.dataset || (incoming && params.get('ds')) || app.current);
  const branch = $derived(
    branchParam(handoff ? handoff.branch : incoming ? params.get('branch') : app.queryBranch),
  );

  setQueryScope(() => {
    if (!incoming) return null;
    const opening = { link };
    if (name && name !== app.current) app.setDataset(name);
    app.queryBranch = branch ?? '';
    app.queryAt =
      handoff?.atCommit != null ? 'commit:' + handoff.atCommit : (params.get('at') ?? '');
    applied = page.url;
    return opening;
  });

  // Navigating away while the gate is closed abandons the handoff.
  onDestroy(() => {
    app.pendingQuery = null;
  });
</script>

<ReadWorkspace {name} {branch} {children} />
