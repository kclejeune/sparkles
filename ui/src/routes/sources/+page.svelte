<script lang="ts">
  // The resource catalog: its records, the datasets that use them and the running operations.
  import { onDestroy, untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { auth } from '$lib/auth.svelte';
  import { fmtBytes, fmtCount, fmtInt } from '$lib/format';
  import { useCommands } from '$lib/launcher.svelte';
  import { routes } from '$lib/routes';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import {
    allows,
    catalogLicenseSuggestions,
    catalogRegistrySuggestions,
    currentVersion,
    isSourceTask,
    sourceError,
    storageFigures,
    usageByDataset,
  } from '$lib/sources';
  import { searchCatalogResources, type HarvestCandidate, type Resource } from '$lib/sources-api';
  import { LatestRun } from '$lib/supersede';
  import { taskActive, taskFeed } from '$lib/tasks.svelte';
  import Icon from '$components/Icon.svelte';
  import PageActions from '$components/PageActions.svelte';
  import SubTabs from '$components/SubTabs.svelte';
  import LoadDialog from '$components/sources/LoadDialog.svelte';
  import RegisterDialog from '$components/sources/RegisterDialog.svelte';
  import RegistryBrowser from '$components/sources/RegistryBrowser.svelte';
  import SourceFigures from '$components/sources/SourceFigures.svelte';
  import SourceTaskPanel from '$components/sources/SourceTaskPanel.svelte';

  type View = 'resources' | 'registries' | 'datasets' | 'tasks';
  const view = $derived.by<View>(() => {
    const v = page.url.searchParams.get('view');
    return v === 'registries' || v === 'datasets' || v === 'tasks' ? v : 'resources';
  });
  const setView = (v: View) =>
    goto(routes.sources({ view: v === 'resources' ? null : v }), { reset: false });

  const DEFAULT_PAGE_SIZE = 20;
  let q = $state('');
  let registryFilter = $state('');
  let licenseFilter = $state('');
  let kind = $state<'' | 'source' | 'vocabulary' | 'dataset'>('');
  let pageSize = $state(DEFAULT_PAGE_SIZE);
  let offset = $state(0);
  let knownRegistries = $state.raw<string[]>([]);

  const registrySuggestions = $derived(
    catalogRegistrySuggestions(sourceCatalog.resources, knownRegistries),
  );
  const licenseSuggestions = $derived(catalogLicenseSuggestions(sourceCatalog.resources));

  const serverQueryActive = $derived(
    Boolean(q.trim() || registryFilter.trim() || licenseFilter.trim()),
  );
  const hasAnyFilter = $derived(serverQueryActive || kind !== '');

  const currentSearchKey = $derived(
    JSON.stringify([q.trim(), registryFilter.trim(), licenseFilter.trim(), kind, pageSize, offset]),
  );

  let serverRows = $state.raw<Resource[] | null>(null);
  let serverRowsGrants = $state<string | null>(null);
  let serverResultKey = $state<string | null>(null);
  let serverHasNext = $state(false);
  let serverTotal = $state<number | null>(null);
  let searching = $state(false);
  let searchPending = $state(false);
  let searchError = $state<string | null>(null);

  const searchRuns = new LatestRun();
  let debounceTimer: ReturnType<typeof setTimeout> | undefined;
  onDestroy(() => {
    clearTimeout(debounceTimer);
    searchRuns.abortAll();
  });

  function clearServerSearchState() {
    clearTimeout(debounceTimer);
    searchPending = false;
    searchRuns.abort('search');
    searching = false;
    serverRows = null;
    serverRowsGrants = null;
    serverResultKey = null;
    serverHasNext = false;
    serverTotal = null;
    searchError = null;
  }

  async function runServerSearch(nextOffset = offset) {
    clearTimeout(debounceTimer);
    searchPending = false;
    if (!serverQueryActive) {
      clearServerSearchState();
      return;
    }
    const owns = searchRuns.claim('search');
    const reqGrants = sourceCatalog.grants;
    searching = true;
    searchError = null;
    const reqQ = q.trim();
    const reqRegistry = registryFilter.trim();
    const reqLicense = licenseFilter.trim();
    const reqOffset = Math.max(0, nextOffset);
    const reqLimit = pageSize;
    const reqKind = kind;
    const reqKey = JSON.stringify([reqQ, reqRegistry, reqLicense, reqKind, reqLimit, reqOffset]);
    try {
      const list = await searchCatalogResources(
        {
          q: reqQ || undefined,
          registry: reqRegistry || undefined,
          license: reqLicense || undefined,
          limit: reqKind ? undefined : reqLimit + 1,
          offset: reqKind ? 0 : reqOffset,
        },
        { signal: searchRuns.signal('search') },
      );
      if (!owns() || sourceCatalog.grants !== reqGrants) return;
      serverRowsGrants = reqGrants;
      serverResultKey = reqKey;
      if (reqKind) {
        const filtered = list.resources.filter((r) => r.kind === reqKind);
        serverTotal = filtered.length;
        serverHasNext = filtered.length > reqOffset + reqLimit;
        serverRows = filtered.slice(reqOffset, reqOffset + reqLimit);
      } else {
        serverTotal = null;
        serverHasNext = list.resources.length > reqLimit;
        serverRows = list.resources.slice(0, reqLimit);
      }
    } catch (e) {
      if (!owns() || sourceCatalog.grants !== reqGrants) return;
      sourceCatalog.noteFailure(e);
      serverRows = null;
      serverRowsGrants = null;
      serverResultKey = null;
      serverHasNext = false;
      serverTotal = null;
      searchError = sourceError(e);
    } finally {
      if (owns()) searching = false;
    }
  }

  function scheduleSearch(immediate = false) {
    offset = 0;
    clearTimeout(debounceTimer);
    searchRuns.abort('search');
    searching = false;
    searchError = null;
    if (!serverQueryActive) {
      clearServerSearchState();
      return;
    }
    if (immediate) {
      searchPending = false;
      void runServerSearch(0);
    } else {
      searchPending = true;
      debounceTimer = setTimeout(() => {
        searchPending = false;
        void runServerSearch(0);
      }, 200);
    }
  }

  function clearFilters() {
    q = '';
    registryFilter = '';
    licenseFilter = '';
    kind = '';
    offset = 0;
    clearServerSearchState();
  }

  function goToOffset(nextOffset: number) {
    if (searching || searchPending) return;
    if (serverQueryActive && !serverResultsCurrent && nextOffset > 0) return;
    offset = Math.max(0, nextOffset);
    if (serverQueryActive) void runServerSearch(offset);
  }

  // Synchronously clear cached server search results when grants change, and keep active
  // searches synchronized after catalog refreshes or mutations.
  let syncedGrants = untrack(() => sourceCatalog.grants);
  $effect(() => {
    const grants = sourceCatalog.grants;
    void sourceCatalog.epoch;
    const grantsChanged = grants !== syncedGrants;
    syncedGrants = grants;
    untrack(() => {
      if (grantsChanged) clearServerSearchState();
      if (serverQueryActive && sourceCatalog.visible) void runServerSearch(offset);
    });
  });

  const authorizedServerRows = $derived(
    serverRows !== null && serverRowsGrants === sourceCatalog.grants ? serverRows : null,
  );
  const serverResultsCurrent = $derived(
    authorizedServerRows !== null && serverResultKey === currentSearchKey,
  );
  const localMatching = $derived.by(() =>
    kind ? sourceCatalog.resources.filter((r) => r.kind === kind) : sourceCatalog.resources,
  );
  const rows = $derived(
    serverQueryActive
      ? (authorizedServerRows ?? [])
      : localMatching.slice(offset, offset + pageSize),
  );
  const pagerBusy = $derived(searching || searchPending);
  const hasPrev = $derived(serverQueryActive ? serverResultsCurrent && offset > 0 : offset > 0);
  const hasNext = $derived(
    serverQueryActive
      ? serverResultsCurrent && serverHasNext
      : offset + pageSize < localMatching.length,
  );
  const knownTotal = $derived(
    serverQueryActive ? (serverResultsCurrent ? serverTotal : null) : localMatching.length,
  );
  const pageNumber = $derived(Math.floor(offset / pageSize) + 1);
  const rangeStart = $derived(rows.length ? offset + 1 : 0);
  const rangeEnd = $derived(offset + rows.length);

  // Each usage read walks the manifests of every dataset. The table asks for the rows it
  // shows, and the figures over all of a large catalog wait for a request.
  const all = $derived(sourceCatalog.resources.map((r) => r.id));
  let everything = $state(false);
  const wanted = $derived(
    everything || all.length <= DEFAULT_PAGE_SIZE ? all : rows.map((r) => r.id),
  );
  $effect(() => sourceCatalog.readUsage(wanted));
  const usages = $derived(sourceCatalog.usages(all));
  const figures = $derived(storageFigures(usages));
  const datasets = $derived(usageByDataset(usages));
  const reading = $derived(wanted.some((id) => sourceCatalog.usage(id).loading));
  const failures = $derived(wanted.filter((id) => sourceCatalog.usage(id).error !== null).length);

  const active = $derived(taskFeed.tasks.filter(isSourceTask).filter(taskActive).length);
  const canRegister = $derived((sourceCatalog.access?.create ?? []).length > 0);
  const canAddAnyVersion = $derived(sourceCatalog.resources.some((r) => allows(r, 'add-version')));
  const canLoad = $derived(sourceCatalog.resources.some((r) => allows(r, 'load')));
  let registering = $state(false);
  let registerCandidate = $state.raw<HarvestCandidate | null>(null);
  let loading = $state(false);
  const canOpenRegisterDialog = $derived.by(() => {
    if (!registering) return false;
    if (!registerCandidate) return canRegister;
    const existing = sourceCatalog.find(registerCandidate.id);
    return existing ? allows(existing, 'add-version') : canRegister;
  });
  // a lost grant closes the dialog for good, so that a later grant does not bring it back
  $effect(() => {
    if (registering && !canOpenRegisterDialog) {
      registering = false;
      registerCandidate = null;
    }
    if (!canLoad) loading = false;
  });
  let refreshing = $state(false);
  async function refresh() {
    refreshing = true;
    await sourceCatalog.changed();
    refreshing = false;
  }

  useCommands(() => [
    { id: 'sources.refresh', label: 'Refresh the catalog', icon: 'refresh', run: refresh },
    ...(canRegister
      ? [
          {
            id: 'sources.register',
            label: 'Register a source…',
            icon: 'plus',
            run: () => {
              registerCandidate = null;
              registering = true;
            },
          },
        ]
      : []),
  ]);
</script>

<svelte:head><title>Sources | Sparkles</title></svelte:head>

{#snippet coverage()}
  {#if reading}
    <p class="faint" role="status"><span class="spinner"></span> Reading usage…</p>
  {:else if usages.length < all.length}
    <p class="faint">
      The figures cover {fmtInt(usages.length)} of {fmtCount(all.length, 'resource')}{failures
        ? `, and ${fmtCount(failures, 'read')} failed`
        : ''}.
      <button
        class="btn sm"
        onclick={() => {
          everything = true;
          sourceCatalog.readUsage(
            all.filter((id) => sourceCatalog.usage(id).data === null),
            true,
          );
        }}>Read the rest</button
      >
    </p>
  {/if}
{/snippet}

<div class="page-container">
  <header class="page-head">
    <div>
      <h1>Sources</h1>
      <p class="muted">
        Versioned sources, vocabularies and datasets with their licences, and the graphs loaded from
        them.
      </p>
    </div>
    <PageActions>
      <button class="btn" onclick={refresh} disabled={refreshing}>
        <Icon name="refresh" size={14} /> Refresh
      </button>
      {#if auth.serverAdmin && sourceCatalog.admin}
        <a class="btn" href="{routes.base}/admin/storage#source-store">Store totals</a>
      {/if}
      {#if canLoad}
        <button class="btn" onclick={() => (loading = true)}>
          <Icon name="download" size={14} /> Load…
        </button>
      {/if}
      {#if canRegister}
        <button
          class="btn primary"
          data-primary
          onclick={() => {
            registerCandidate = null;
            registering = true;
          }}
        >
          <Icon name="plus" size={14} /> Register source
        </button>
      {/if}
    </PageActions>
  </header>

  {#if sourceCatalog.error}
    <div class="error-box" role="alert">
      <strong>The catalog could not be read again.</strong>
      {sourceCatalog.error}
    </div>
  {/if}

  <SubTabs
    label="Catalog"
    value={view}
    onchange={setView}
    items={[
      { id: 'resources', label: 'Resources', count: all.length },
      { id: 'registries', label: 'External registries' },
      { id: 'datasets', label: 'By dataset' },
      { id: 'tasks', label: 'Tasks', count: active || null },
    ]}
  />

  <div class="view" role="tabpanel" id="panel-{view}" aria-labelledby="tab-{view}">
    {#if view === 'tasks'}
      <SourceTaskPanel limit={50} />
    {:else if view === 'registries'}
      <RegistryBrowser
        onregistries={(names) => (knownRegistries = names)}
        onregister={canRegister || canAddAnyVersion
          ? (candidate) => {
              registerCandidate = candidate;
              registering = true;
            }
          : undefined}
      />
    {:else}
      <SourceFigures {figures} label="Storage of the sources you can see" />
      {@render coverage()}
      {#if view === 'datasets'}
        <section class="panel" aria-label="Usage by dataset">
          {#if datasets.length}
            <div class="table-scroll">
              <table class="data">
                <thead>
                  <tr>
                    <th>Dataset</th><th>Resources</th><th class="num">Graphs</th>
                    <th class="num">Logical bytes</th><th class="num">Stored bytes</th>
                  </tr>
                </thead>
                <tbody>
                  {#each datasets as d (d.dataset)}
                    <tr>
                      <td
                        ><a class="mono" href={routes.dataset(d.dataset, { tab: 'sources' })}
                          >{d.dataset}</a
                        ></td
                      >
                      <td class="wrap">
                        {#each d.resources as id, i (id)}{i ? ', ' : ''}<a
                            class="mono"
                            href={routes.source(id)}>{id}</a
                          >{/each}
                      </td>
                      <td class="num">{fmtInt(d.bindings)}</td>
                      <td class="num">{fmtBytes(d.logical)}</td>
                      <td class="num">{fmtBytes(d.stored)}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
            <p class="note faint">
              A file that several datasets load is stored once, so the stored bytes of the datasets
              do not add up to the total.
            </p>
          {:else}
            <p class="panel-body faint">
              {reading
                ? 'Reading usage…'
                : 'No dataset you can read has a graph from these sources.'}
            </p>
          {/if}
        </section>
      {:else}
        <SourceTaskPanel quiet filter={taskActive} />
        <form
          class="page-context catalog-filters"
          role="search"
          aria-label="Search catalog resources"
          onsubmit={(e) => {
            e.preventDefault();
            scheduleSearch(true);
          }}
        >
          <label class="form-row grow"
            >Search <input
              class="input"
              type="search"
              bind:value={q}
              oninput={() => scheduleSearch(false)}
              placeholder="ID, title, description, namespace, URL…"
            /></label
          >
          <label class="form-row"
            >Registry <input
              class="input"
              type="search"
              list="catalog-registry-suggestions"
              bind:value={registryFilter}
              oninput={() => scheduleSearch(false)}
              placeholder="Prefix or URL"
            /></label
          >
          <datalist id="catalog-registry-suggestions">
            {#each registrySuggestions as r (r)}<option value={r}></option>{/each}
          </datalist>
          <label class="form-row"
            >Licence <input
              class="input"
              type="search"
              list="catalog-license-suggestions"
              bind:value={licenseFilter}
              oninput={() => scheduleSearch(false)}
              placeholder="e.g. CC-BY-4.0"
            /></label
          >
          <datalist id="catalog-license-suggestions">
            {#each licenseSuggestions as lic (lic)}<option value={lic}></option>{/each}
          </datalist>
          <label class="form-row"
            >Kind
            <select class="select" bind:value={kind} onchange={() => scheduleSearch(true)}>
              <option value="">All</option>
              <option value="source">Sources</option>
              <option value="vocabulary">Vocabularies</option>
              <option value="dataset">Datasets</option>
            </select></label
          >
          <label class="form-row"
            >Per page
            <select
              class="select"
              bind:value={pageSize}
              onchange={() => {
                if (serverQueryActive) scheduleSearch(true);
                else offset = 0;
              }}
            >
              <option value={20}>20</option>
              <option value={50}>50</option>
              <option value={100}>100</option>
            </select></label
          >
          {#if hasAnyFilter}
            <button type="button" class="btn sm" onclick={clearFilters}>Clear filters</button>
          {/if}
        </form>
        {#if searchError}
          <div class="error-box" role="alert">
            <strong>Catalog search failed.</strong>
            {searchError}
            <button type="button" class="btn sm" onclick={() => void runServerSearch(offset)}
              >Retry</button
            >
          </div>
        {/if}
        <section class="panel" aria-label="Resources">
          {#if pagerBusy}
            <p class="note faint" role="status">
              <span class="spinner" aria-hidden="true"></span> Searching catalog…
            </p>
          {/if}
          {#if rows.length}
            <div class="table-scroll">
              <table class="data">
                <thead>
                  <tr>
                    <th>Resource</th><th>Kind</th><th>Current version</th><th>Licence</th>
                    <th class="num">Graphs</th><th class="num">Logical bytes</th>
                    <th class="num">Stored bytes</th><th>Access</th>
                  </tr>
                </thead>
                <tbody>
                  {#each rows as r (r.id)}
                    {@const read = sourceCatalog.usage(r.id)}
                    {@const now = currentVersion(r)}
                    {@const blank = read.error !== null ? 'Unknown' : '…'}
                    <tr>
                      <td>
                        <a class="name" href={routes.source(r.id)}>{r.title}</a>
                        <span class="mono faint">{r.id}</span>
                      </td>
                      <td class="muted">{r.kind}</td>
                      <td>
                        {#if now}<a class="mono" href={routes.sourceVersion(r.id, now.version)}
                            >{now.version}</a
                          >{:else}<span class="faint"
                            >{r.versions.length ? 'All retired' : 'None'}</span
                          >{/if}
                      </td>
                      <td
                        ><span class="wrap">{r.license ?? 'Unknown'}</span>
                        {#if r.licenseClass === 'restricted' && !r.acceptance}<span
                            class="badge warn">terms not accepted</span
                          >{/if}</td
                      >
                      <td class="num">{read.data ? fmtInt(read.data.bindings.length) : blank}</td>
                      <td class="num">{read.data ? fmtBytes(read.data.logicalBytes) : blank}</td>
                      <td class="num">{read.data ? fmtBytes(read.data.storedBytes) : blank}</td>
                      <td class="muted tw:whitespace-nowrap">{r.access.tier}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
            {#if hasPrev || hasNext || (knownTotal !== null && knownTotal > pageSize) || (serverQueryActive && pagerBusy && authorizedServerRows !== null && serverHasNext)}
              <nav class="pager" aria-label="Catalog pagination">
                <span class="muted" role="status">
                  Showing {fmtInt(rangeStart)}–{fmtInt(rangeEnd)}{#if knownTotal !== null}
                    {' '}of {fmtInt(knownTotal)}{/if} (page {fmtInt(pageNumber)})
                </span>
                <div class="pager-buttons">
                  <button
                    type="button"
                    class="btn sm"
                    disabled={!hasPrev || pagerBusy}
                    onclick={() => goToOffset(offset - pageSize)}>Previous</button
                  >
                  <button
                    type="button"
                    class="btn sm"
                    disabled={!hasNext || pagerBusy}
                    onclick={() => goToOffset(offset + pageSize)}>Next</button
                  >
                </div>
              </nav>
            {/if}
          {:else if !pagerBusy && !searchError}
            <p class="panel-body faint">
              {#if offset > 0}
                No resources on page {fmtInt(pageNumber)}.
                <button type="button" class="btn sm" onclick={() => goToOffset(0)}
                  >Back to first page</button
                >
              {:else if hasAnyFilter}
                No resource matches the current search or filters.
              {:else}
                The catalog has no resources yet.
              {/if}
            </p>
          {/if}
        </section>
      {/if}
    {/if}
  </div>
</div>

{#if canOpenRegisterDialog}
  <RegisterDialog
    initial={registerCandidate}
    onclose={() => {
      registering = false;
      registerCandidate = null;
    }}
    ondone={(id) => {
      registering = false;
      registerCandidate = null;
      void goto(routes.source(id));
    }}
  />
{/if}
{#if loading && canLoad}<LoadDialog onclose={() => (loading = false)} />{/if}

<style>
  .view {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--gap);
  }
  p {
    margin: 0;
  }
  .name {
    font-weight: 600;
    color: var(--text);
    margin-right: 6px;
  }
  .wrap {
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .note {
    padding: var(--sp-2) 14px;
    border-top: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .catalog-filters {
    align-items: center;
  }
  .grow {
    flex: 1 1 15rem;
  }
  .grow > input {
    min-width: 11rem;
    flex: 1 1 auto;
  }
  .pager {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
    padding: var(--sp-2) 14px;
    border-top: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .pager-buttons {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }
</style>
