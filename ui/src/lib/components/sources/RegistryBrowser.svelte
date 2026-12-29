<script lang="ts">
  // Browse configured external registries (and the built-in OBO Foundry registry), preview
  // matching fetchable resources without mutating the catalog, and trigger dry-run Fetch or
  // Install into a dataset with live transfer progress.
  import { onMount, untrack } from 'svelte';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { fmtBytes, fmtCount, fmtInt } from '$lib/format';
  import { routes } from '$lib/routes';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { sourceLeases } from '$lib/source-leases.svelte';
  import {
    BUILTIN_REGISTRY,
    allows,
    canHarvestCatalog,
    candidateOptionalMeta,
    candidateTotalBytes,
    distributionFormatLabel,
    registryOptions,
    sourceError,
  } from '$lib/sources';
  import {
    harvestCatalogRegistry,
    listCatalogSources,
    type HarvestCandidate,
    type SourceTask,
  } from '$lib/sources-api';
  import { LatestRun } from '$lib/supersede';
  import { taskActive } from '$lib/tasks.svelte';
  import Icon from '$components/Icon.svelte';
  import HarvestInstallDialog from './HarvestInstallDialog.svelte';
  import SourceTaskPanel from './SourceTaskPanel.svelte';

  let {
    onregistries,
    onregister,
  }: {
    /** Reports configured registry names back to the parent page for catalog filter suggestions. */
    onregistries?: (names: string[]) => void;
    /** Opens the manual registration dialog prefilled from a registry candidate. */
    onregister?: (candidate: HarvestCandidate) => void;
  } = $props();

  const lease = sourceLeases();
  const runs = new LatestRun();
  onMount(() => () => runs.abortAll());

  let configuredRegistries = $state.raw<string[]>([]);
  let loadingRegistries = $state(false);
  let registriesError = $state<string | null>(null);
  let registriesLoaded = $state(false);

  const options = $derived(registryOptions(configuredRegistries));
  let selectedRegistry = $state(BUILTIN_REGISTRY);
  let userPickedRegistry = $state(false);
  let query = $state('');
  let pageSize = $state(20);
  let offset = $state(0);
  let displayedOffset = $state(0);

  let candidates = $state.raw<HarvestCandidate[]>([]);
  let hasNext = $state(false);
  let searched = $state(false);
  let searching = $state(false);
  let searchError = $state<string | null>(null);
  let lastSearchedRegistry = $state('');
  let lastSearchedQuery = $state('');

  /** Track tasks launched from this browser so their final state remains visible right here. */
  let startedTaskIds = $state.raw<Set<string>>(new Set());

  type ActionDialog = { candidate: HarvestCandidate; mode: 'fetch' | 'install' };
  let actionDialog = $state.raw<ActionDialog | null>(null);

  const canHarvest = $derived(canHarvestCatalog(sourceCatalog.access, sourceCatalog.resources));
  const createScopes = $derived(sourceCatalog.access?.create ?? []);
  const canWriteCatalog = $derived(
    createScopes.length > 0 || sourceCatalog.resources.some((r) => allows(r, 'fetch')),
  );
  const canWriteAnyDataset = $derived(
    auth.serverAdmin || app.datasets.some((d) => auth.can(d.name, 'write')),
  );

  // Close action dialog and clear in-flight/cached harvest results if write privileges are revoked.
  $effect(() => {
    if (!canHarvest) {
      actionDialog = null;
      runs.abort('harvest');
      searching = false;
      searched = false;
      candidates = [];
      hasNext = false;
      offset = 0;
      displayedOffset = 0;
      searchError = null;
      lastSearchedRegistry = '';
      lastSearchedQuery = '';
    }
  });

  async function loadRegistries() {
    const owns = runs.claim('registries');
    loadingRegistries = true;
    registriesError = null;
    try {
      const res = await listCatalogSources(
        { registries: true },
        { signal: runs.signal('registries') },
      );
      if (!owns()) return;
      const names = res.registries ?? [];
      configuredRegistries = names;
      registriesLoaded = true;
      onregistries?.(names);
      const nextOptions = registryOptions(names);
      const prevRegistry = selectedRegistry;
      if (!userPickedRegistry && names.length > 0) {
        selectedRegistry = nextOptions[0].name;
      } else if (!nextOptions.some((o) => o.name === selectedRegistry)) {
        selectedRegistry = nextOptions[0]?.name ?? BUILTIN_REGISTRY;
      }
      if (selectedRegistry !== prevRegistry) {
        runs.abort('harvest');
        searching = false;
        offset = 0;
        displayedOffset = 0;
        searched = false;
        candidates = [];
        hasNext = false;
        searchError = null;
        lastSearchedRegistry = '';
        lastSearchedQuery = '';
      }
    } catch (e) {
      if (!owns()) return;
      sourceCatalog.noteFailure(e);
      registriesError = sourceError(e);
    } finally {
      if (owns()) loadingRegistries = false;
    }
  }

  $effect(() => {
    void [sourceCatalog.epoch, sourceCatalog.grants];
    untrack(() => void loadRegistries());
  });

  async function runSearch(nextOffset = 0) {
    if (!canHarvest || !selectedRegistry) return;
    const access = lease(() => canHarvest);
    if (!access) return;

    const owns = runs.claim('harvest');
    searching = true;
    searchError = null;
    offset = Math.max(0, nextOffset);
    const reqRegistry = selectedRegistry;
    const reqQuery = query.trim();
    const limit = pageSize;

    try {
      const preview = await harvestCatalogRegistry(
        {
          registry: reqRegistry,
          query: reqQuery || undefined,
          limit: limit + 1,
          offset,
        },
        access.beforeSend,
        { signal: runs.signal('harvest') },
      );
      if (!owns() || !access.stands()) return;
      hasNext = preview.candidates.length > limit;
      candidates = preview.candidates.slice(0, limit);
      displayedOffset = offset;
      searched = true;
      lastSearchedRegistry = reqRegistry;
      lastSearchedQuery = reqQuery;
    } catch (e) {
      if (!owns() || !access.stands()) return;
      sourceCatalog.noteFailure(e);
      searchError = sourceError(e, { registry: true });
    } finally {
      if (owns()) searching = false;
    }
  }

  function onRegistryChange() {
    runs.abort('harvest');
    searching = false;
    userPickedRegistry = true;
    offset = 0;
    displayedOffset = 0;
    searched = false;
    candidates = [];
    hasNext = false;
    searchError = null;
    lastSearchedRegistry = '';
    lastSearchedQuery = '';
  }

  function onQueryInput() {
    runs.abort('harvest');
    searching = false;
    offset = 0;
    searchError = null;
  }

  function onSubmit(event: SubmitEvent) {
    event.preventDefault();
    void runSearch(0);
  }

  function onStarted(task: SourceTask) {
    startedTaskIds = new Set([...startedTaskIds, task.id]);
  }

  const queryDirty = $derived(
    !searched || selectedRegistry !== lastSearchedRegistry || query.trim() !== lastSearchedQuery,
  );
  const pageNumber = $derived(Math.floor(displayedOffset / pageSize) + 1);
  const rangeStart = $derived(candidates.length ? displayedOffset + 1 : 0);
  const rangeEnd = $derived(displayedOffset + candidates.length);
</script>

<div class="stack">
  <SourceTaskPanel quiet filter={(t) => taskActive(t) || startedTaskIds.has(t.id)} />

  {#if !canHarvest}
    <section class="panel" aria-label="External registry access notice">
      <div class="panel-head">
        <h2>Browse external registries</h2>
        <span class="badge">read-only</span>
      </div>
      <div class="panel-body stack">
        <p class="muted">
          Previewing external registries and installing resources require a read-write catalog
          grant. Your current access lets you browse registered resources in the catalog, but
          harvesting, fetching and installing are disabled.
        </p>
        {#if registriesLoaded && configuredRegistries.length}
          <p class="small faint">
            Configured registries on this server:
            {#each configuredRegistries as name, i (name)}{i ? ', ' : ''}<span class="mono"
                >{name}</span
              >{/each}.
          </p>
        {/if}
      </div>
    </section>
  {/if}

  {#if registriesError}
    <div class="error-box" role="alert">
      <strong>Could not list configured registries.</strong>
      {registriesError}
      <button type="button" class="btn sm" onclick={() => void loadRegistries()}>Retry</button>
    </div>
  {/if}

  <form
    class="page-context registry-toolbar"
    role="search"
    aria-label="Search external registry"
    onsubmit={onSubmit}
  >
    <label class="form-row">
      Registry
      <select
        class="select"
        bind:value={selectedRegistry}
        disabled={!canHarvest || loadingRegistries}
        onchange={onRegistryChange}
      >
        {#each options as opt (opt.name)}
          <option value={opt.name}>
            {opt.name}{opt.configured ? '' : ' (built-in)'}
          </option>
        {/each}
      </select>
    </label>

    <label class="form-row grow">
      Query
      <input
        class="input"
        type="search"
        bind:value={query}
        oninput={onQueryInput}
        disabled={!canHarvest}
        placeholder="Title, ID, licence, description…"
      />
    </label>

    <label class="form-row">
      Per page
      <select
        class="select"
        bind:value={pageSize}
        disabled={!canHarvest || searching}
        onchange={() => {
          offset = 0;
          if (searched && !queryDirty) void runSearch(0);
        }}
      >
        <option value={10}>10</option>
        <option value={20}>20</option>
        <option value={50}>50</option>
      </select>
    </label>

    <button
      type="submit"
      class="btn primary"
      disabled={!canHarvest || searching || !selectedRegistry}
    >
      {#if searching}
        <span class="spinner" aria-hidden="true"></span> Searching…
      {:else}
        <Icon name="search" size={14} /> Search registry
      {/if}
    </button>
  </form>

  {#if searchError}
    <div class="error-box" role="alert">
      <strong>Registry preview failed.</strong>
      {searchError}
      {#if canHarvest}
        <button type="button" class="btn sm" onclick={() => void runSearch(offset)}>Retry</button>
      {/if}
    </div>
  {/if}

  <section class="panel" aria-labelledby="registry-results-title">
    <div class="panel-head">
      <h2 id="registry-results-title">
        {#if searched}
          Preview results from <span class="mono">{lastSearchedRegistry}</span>
        {:else}
          External registry preview
        {/if}
      </h2>
      {#if searched}
        <span class="count-badge">{fmtInt(candidates.length)}{hasNext ? '+' : ''}</span>
      {/if}
      <span class="spacer"></span>
      {#if loadingRegistries}
        <span class="faint small" role="status">
          <span class="spinner" aria-hidden="true"></span> Checking registries…
        </span>
      {:else if configuredRegistries.length}
        <span class="faint small">
          {fmtCount(configuredRegistries.length, 'configured registry', 'configured registries')}
        </span>
      {:else if registriesLoaded}
        <span class="faint small">Using built-in OBO Foundry registry</span>
      {/if}
    </div>

    {#if !canHarvest}
      <p class="panel-body faint">
        Sign in with a read-write catalog grant to search and preview external registries.
      </p>
    {:else if searching && !searched}
      <p class="panel-body faint" role="status">
        <span class="spinner" aria-hidden="true"></span> Fetching registry metadata from
        <span class="mono">{selectedRegistry}</span>…
      </p>
    {:else if !searched}
      <div class="panel-body stack">
        <p class="muted">
          Choose a registry and run a search to preview fetchable ontologies and datasets. Previews
          never register resources or write to datasets until you review and confirm a dry-run plan.
        </p>
      </div>
    {:else if candidates.length === 0}
      <p class="panel-body faint">
        {#if offset > 0}
          No more entries on page {fmtInt(pageNumber)}.
        {:else if lastSearchedQuery}
          No entries in <span class="mono">{lastSearchedRegistry}</span> match "{lastSearchedQuery}".
        {:else}
          The registry <span class="mono">{lastSearchedRegistry}</span> returned no previewable entries.
        {/if}
      </p>
    {:else}
      <ul class="candidate-list" aria-label="Registry preview candidates">
        {#each candidates as c, i (`${c.id}-${c.version ?? ''}-${i}`)}
          {@const registered = sourceCatalog.find(c.id)}
          {@const meta = candidateOptionalMeta(c)}
          {@const license = meta.license ?? registered?.license}
          {@const description = meta.description ?? registered?.description}
          {@const totals = candidateTotalBytes(c)}
          {@const hasFiles = c.distributions.length > 0}
          {@const fetchable = hasFiles && canWriteCatalog}
          {@const installable = hasFiles && canWriteCatalog && canWriteAnyDataset}
          <li class="candidate">
            <div class="candidate-main">
              <div class="candidate-head">
                <strong class="candidate-title">{c.title}</strong>
                <span class="mono faint">{c.id}</span>
                {#if c.version}
                  <span class="badge">{c.version}</span>
                {:else}
                  <span class="badge">unversioned</span>
                {/if}
                {#if license}
                  <span class="badge info">{license}</span>
                {/if}
                {#if registered}
                  <a class="badge ok" href={routes.source(registered.id)}>registered</a>
                {/if}
              </div>

              {#if description}
                <p class="small muted">{description}</p>
              {/if}

              {#if c.namespace}
                <p class="small faint">
                  Namespace <span class="mono wrap">{c.namespace}</span>
                </p>
              {/if}

              {#if hasFiles}
                <div class="dist-row">
                  <span class="small muted">
                    {fmtCount(totals.total, 'distribution')}
                    {#if totals.known > 0}
                      · {totals.known < totals.total ? 'at least ' : ''}{fmtBytes(totals.bytes)}
                    {/if}
                  </span>
                  {#each c.distributions.slice(0, 3) as d, di (di)}
                    <span class="dist-chip" title={d.url}>
                      <span class="badge">{distributionFormatLabel(d)}</span>
                      <span class="faint small"
                        >{d.byteSize != null ? fmtBytes(d.byteSize) : 'size unknown'}</span
                      >
                    </span>
                  {/each}
                  {#if c.distributions.length > 3}
                    <span class="faint small">+{c.distributions.length - 3} more</span>
                  {/if}
                </div>
              {:else}
                <p class="small faint">No downloadable distributions listed.</p>
              {/if}
            </div>

            <div class="candidate-actions">
              <button
                type="button"
                class="btn sm"
                disabled={!fetchable}
                title={!hasFiles
                  ? 'No downloadable distributions listed'
                  : !canWriteCatalog
                    ? 'Requires a read-write catalog grant'
                    : 'Preview and fetch into source store'}
                onclick={() => (actionDialog = { candidate: c, mode: 'fetch' })}
              >
                Fetch…
              </button>
              <button
                type="button"
                class="btn sm"
                disabled={!installable}
                title={!hasFiles
                  ? 'No downloadable distributions listed'
                  : !canWriteAnyDataset
                    ? 'Requires write access to a dataset'
                    : 'Preview and install into a dataset'}
                onclick={() => (actionDialog = { candidate: c, mode: 'install' })}
              >
                <Icon name="download" size={13} /> Install…
              </button>
            </div>
          </li>
        {/each}
      </ul>
    {/if}

    {#if searched && (displayedOffset > 0 || hasNext || candidates.length > 0)}
      <nav class="pager" aria-label="Registry preview pagination">
        <span class="small muted" role="status">
          {#if candidates.length}
            Showing {fmtInt(rangeStart)}–{fmtInt(rangeEnd)} (page {fmtInt(pageNumber)})
          {:else}
            Page {fmtInt(pageNumber)}
          {/if}
        </span>
        <div class="pager-buttons">
          <button
            type="button"
            class="btn sm"
            disabled={searching || queryDirty || displayedOffset === 0}
            onclick={() => void runSearch(Math.max(0, displayedOffset - pageSize))}
          >
            Previous
          </button>
          <button
            type="button"
            class="btn sm"
            disabled={searching || queryDirty || !hasNext}
            onclick={() => void runSearch(displayedOffset + pageSize)}
          >
            Next
          </button>
        </div>
      </nav>
    {/if}
  </section>
</div>

{#if actionDialog && canHarvest}
  <HarvestInstallDialog
    candidate={actionDialog.candidate}
    mode={actionDialog.mode}
    registry={lastSearchedRegistry || selectedRegistry}
    onclose={() => (actionDialog = null)}
    onstarted={onStarted}
    {onregister}
  />
{/if}

<style>
  .stack {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--gap);
  }
  .panel-body.stack {
    gap: var(--sp-2);
  }
  .registry-toolbar {
    align-items: center;
  }
  .grow {
    flex: 1 1 16rem;
  }
  .grow > input {
    min-width: 12rem;
    flex: 1 1 auto;
  }
  .small {
    font-size: var(--fs-sm);
  }
  .wrap {
    overflow-wrap: anywhere;
  }
  p {
    margin: 0;
  }
  .candidate-list {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .candidate {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--sp-3);
    padding: var(--sp-3) 14px;
    border-top: 1px solid var(--border);
  }
  .candidate:first-child {
    border-top: 0;
  }
  .candidate-main {
    display: grid;
    gap: 6px;
    flex: 1 1 20rem;
    min-width: 0;
  }
  .candidate-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  .candidate-title {
    font-weight: 600;
    color: var(--text);
  }
  .dist-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  .dist-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .candidate-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
    flex: none;
  }
  .pager {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
    padding: var(--sp-2) 14px;
    border-top: 1px solid var(--border);
  }
  .pager-buttons {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
  }
</style>
