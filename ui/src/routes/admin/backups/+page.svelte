<script lang="ts">
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { onMount, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { principalKey } from '$lib/auth';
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

  /**
   * Whose page this is. What was read for one caller is not shown to another, or to the same
   * one without the server's administration.
   */
  const reader = $derived(JSON.stringify([principalKey(auth.who), auth.hasServer('server-admin')]));
  type Read = { by: string; list: (b.Repository | b.RepositoryBrief)[]; error: Error | null };
  let read = $state.raw<Read | null>(null);
  const own = $derived(read?.by === reader ? read : null);
  const repositories = $derived(own?.list ?? []);
  const loaded = $derived(own !== null);
  const error = $derived(own?.error ?? null);
  let readOnly = $state(false);
  let policies = $state.raw<{ by: string; names: string[] } | null>(null);
  const policyNames = $derived(policies?.by === reader ? policies.names : []);
  /** Bumped when a backup task finishes or data changes: tabs reload. */
  let kick = $state(0);

  const admin = $derived(auth.serverAdmin);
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
  let closed = false;
  async function loadRepositories() {
    if (closed) return;
    const id = ++request;
    const by = reader;
    try {
      const list = await b.listRepositories();
      if (id !== request) return;
      read = { by, list, error: null };
      // repositories and policies share one namespace; the count shows on the tab
      if (admin)
        b.listPolicies().then(
          (p) => {
            if (id === request) policies = { by, names: p.map((x) => x.name) };
          },
          () => {},
        );
    } catch (e) {
      if (id === request) read = { by, list: own?.list ?? [], error: e as Error };
    }
  }

  // every caller confirmed after the first read reads them anew
  let confirmed = auth.reader !== null;
  $effect(() => {
    const now = auth.reader !== null;
    if (now && !confirmed && request > 0) untrack(() => void loadRepositories());
    confirmed = now;
  });

  function reload() {
    kick++;
    void loadRepositories();
  }

  function setTab(t: Tab) {
    const p = new URLSearchParams(page.url.search);
    if (t === 'backups') p.delete('tab');
    else p.set('tab', t);
    const qs = p.toString();
    return goto(`${resolve('/admin/backups')}${qs ? `?${qs}` : ''}`, {
      // a tab is a step that Back returns to (ROADMAP item 633)
      reset: false,
    });
  }

  // keep the dataset filter in the URL, so the dataset page can link here
  $effect(() => {
    const cur = page.url.searchParams.get('dataset') ?? '';
    if (dataset === cur) return;
    const p = new URLSearchParams(page.url.search);
    if (dataset) p.set('dataset', dataset);
    else p.delete('dataset');
    goto(`${resolve('/admin/backups')}?${p}`, { replace: true, reset: false });
  });

  onMount(() => {
    void auth.ensure().then(() => {
      confirmed = auth.reader !== null;
      void loadRepositories();
    });
    api.cachedServerInfo().then(
      (s) => (readOnly = s?.readOnly === true),
      () => {},
    );
    // Repositories, policies and backups change through this page or through backup
    // tasks (scheduled policy runs included), so there is no timer of their own: the
    // page reloads when a backup task finishes, which the shared task poller reports.
    const stop = followTasks(reload, b.isBackupTask);
    return () => {
      closed = true;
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
          onloaded={(p) => (policies = { by: reader, names: p.map((x) => x.name) })}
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
