<script lang="ts">
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { onMount } from 'svelte';
  import * as api from '$lib/api';
  import { auth } from '$lib/auth.svelte';
  import * as b from '$lib/backups';
  import ActivityTab from '$components/ActivityTab.svelte';
  import BackupsTable from '$components/BackupsTable.svelte';
  import Icon from '$components/Icon.svelte';
  import SubTabs from '$components/SubTabs.svelte';
  import PoliciesTab from '$components/PoliciesTab.svelte';
  import RepositoriesTab from '$components/RepositoriesTab.svelte';
  import { followTasks } from '$lib/tasks.svelte';

  type Tab = 'backups' | 'repositories' | 'policies' | 'activity';

  let repositories = $state<(b.Repository | b.RepositoryBrief)[]>([]);
  let loaded = $state(false);
  let error = $state<api.ApiError | Error | null>(null);
  let readOnly = $state(false);
  let policyNames = $state<string[]>([]);
  /** Bumped when a backup task finishes or data changes: tabs reload. */
  let kick = $state(0);

  const admin = $derived(auth.hasServer('server-admin'));
  const urlTab = $derived((page.url.searchParams.get('tab') ?? 'backups') as Tab);
  const tabs = $derived<{ id: Tab; label: string; icon: string }[]>([
    { id: 'backups', label: 'Snapshots', icon: 'archive' },
    { id: 'repositories', label: 'Repositories', icon: 'database' },
    ...(admin ? [{ id: 'policies' as const, label: 'Policies', icon: 'clock' }] : []),
    { id: 'activity', label: 'Activity', icon: 'cycle' },
  ]);
  const tab = $derived(tabs.some((t) => t.id === urlTab) ? urlTab : 'backups');
  let dataset = $state(page.url.searchParams.get('dataset') ?? '');

  // unsupported: the server predates backup repositories
  const unsupported = $derived(
    error instanceof api.ApiError && (error.status === 404 || error.status === 501),
  );

  let request = 0;
  async function loadRepositories() {
    const id = ++request;
    try {
      const next = await b.listRepositories();
      if (id !== request) return;
      repositories = next;
      error = null;
      // repositories and policies share one namespace; the count shows on the tab
      if (admin)
        b.listPolicies().then(
          (p) => {
            if (id === request) policyNames = p.map((x) => x.name);
          },
          () => {},
        );
    } catch (e) {
      if (id === request) error = e as Error;
    } finally {
      if (id === request) loaded = true;
    }
  }

  function reload() {
    kick++;
    void loadRepositories();
  }

  function setTab(t: Tab) {
    const p = new URLSearchParams(page.url.searchParams);
    if (t === 'backups') p.delete('tab');
    else p.set('tab', t);
    const qs = p.toString();
    return goto(`${resolve('/admin/backups')}${qs ? `?${qs}` : ''}`, {
      // a tab is a step that Back returns to (ROADMAP item 633)
      keepFocus: true,
      noScroll: true,
    });
  }

  // keep the dataset filter in the URL, so the dataset page can link here
  $effect(() => {
    const cur = page.url.searchParams.get('dataset') ?? '';
    if (dataset === cur) return;
    const p = new URLSearchParams(page.url.searchParams);
    if (dataset) p.set('dataset', dataset);
    else p.delete('dataset');
    goto(`${resolve('/admin/backups')}?${p}`, {
      replaceState: true,
      keepFocus: true,
      noScroll: true,
    });
  });

  onMount(() => {
    void auth.ensure().then(loadRepositories);
    api.cachedServerInfo().then(
      (s) => (readOnly = s?.readOnly === true),
      () => {},
    );
    // Repositories, policies and backups change through this page or through backup
    // tasks (scheduled policy runs included), so there is no timer of their own: the
    // page reloads when a backup task finishes, which the shared task poller reports.
    const stop = followTasks(reload, b.isBackupTask);
    return () => {
      request++;
      stop();
    };
  });

  const reachableCount = $derived(repositories.filter(b.reachable).length);
  import { useCommands, useSearchField } from '$lib/launcher.svelte';
  useSearchField('input[aria-label="Search backups"]', () =>
    tab === 'backups' ? undefined : setTab('backups'),
  );
  useCommands(() => [
    { id: 'backups.refresh', label: 'Refresh backup repositories', run: reload },
    { id: 'backups.activity', label: 'Open backup activity', run: () => setTab('activity') },
  ]);
</script>

<svelte:head><title>Backups | Sparkles</title></svelte:head>

<div class="page-container">
  <header class="page-head"><h1>Backups</h1></header>

  {#if unsupported}
    <div class="empty panel">
      <Icon name="archive" size={24} />
      <p>This server has no backup repositories.</p>
      <p class="faint small">
        It is an older version or was built without backup support. <a href={resolve('/datasets')}
          >Datasets</a
        > can still write an N-Quads dump.
      </p>
    </div>
  {:else}
    {#if error}
      <div class="error-box">
        <strong>Could not load repositories.</strong>
        {api.errorMessage(error)}
      </div>
    {/if}

    <SubTabs
      label="Backups"
      items={tabs.map((t) => ({
        ...t,
        count:
          t.id === 'repositories' && loaded
            ? repositories.length
            : t.id === 'policies' && policyNames.length
              ? policyNames.length
              : null,
      }))}
      value={tab}
      onchange={setTab}
    >
      {#snippet end()}
        <span class="summary">
          {#if !loaded}Loading…{:else if unsupported}Not available on this server{:else}{repositories.length}
            repositor{repositories.length === 1 ? 'y' : 'ies'}{repositories.length !==
            reachableCount
              ? `, ${repositories.length - reachableCount} unreachable`
              : ''}{admin ? '' : ' · showing datasets you administer'}{/if}
        </span>
        <button class="btn" onclick={reload} aria-label="Refresh" title="Refresh"
          ><Icon name="refresh" size={14} /><span class="lbl">Refresh</span></button
        >
      {/snippet}
    </SubTabs>

    <div class="tabpanel" role="tabpanel" id="panel-{tab}" aria-labelledby="tab-{tab}">
      {#if tab === 'backups'}
        {#if loaded}
          <BackupsTable
            {repositories}
            fallback={!!error}
            {admin}
            {readOnly}
            bind:dataset
            refreshKey={kick}
          />
        {/if}
      {:else if tab === 'repositories'}
        <RepositoriesTab {repositories} {admin} {readOnly} {policyNames} onchanged={reload} />
      {:else if tab === 'policies'}
        <PoliciesTab
          repositories={repositories.filter(b.isFull)}
          {readOnly}
          refreshKey={kick}
          onloaded={(p) => (policyNames = p.map((x) => x.name))}
          onstarted={() => kick++}
        />
      {:else}
        <ActivityTab {admin} {repositories} refreshKey={kick} />
      {/if}
    </div>
  {/if}
</div>

<style>
  .tabpanel {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 12px;
    align-content: start;
  }
  .small {
    font-size: var(--fs-sm);
  }
  /* the row's summary: on a phone the select's options carry the counts */
  .summary {
    white-space: nowrap;
  }
  @media (max-width: 760px) {
    .summary {
      display: none;
    }
  }
</style>
