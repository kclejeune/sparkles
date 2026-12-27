<script lang="ts">
  // The resource catalog: its records, the datasets that use them and the running operations.
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { auth } from '$lib/auth.svelte';
  import { fmtBytes, fmtCount, fmtInt } from '$lib/format';
  import { useCommands } from '$lib/launcher.svelte';
  import { routes } from '$lib/routes';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import {
    allows,
    currentVersion,
    isSourceTask,
    storageFigures,
    usageByDataset,
  } from '$lib/sources';
  import { taskActive, taskFeed } from '$lib/tasks.svelte';
  import Icon from '$components/Icon.svelte';
  import PageActions from '$components/PageActions.svelte';
  import SubTabs from '$components/SubTabs.svelte';
  import LoadDialog from '$components/sources/LoadDialog.svelte';
  import RegisterDialog from '$components/sources/RegisterDialog.svelte';
  import SourceFigures from '$components/sources/SourceFigures.svelte';
  import SourceTaskPanel from '$components/sources/SourceTaskPanel.svelte';

  type View = 'resources' | 'datasets' | 'tasks';
  const view = $derived.by<View>(() => {
    const v = page.url.searchParams.get('view');
    return v === 'datasets' || v === 'tasks' ? v : 'resources';
  });
  const setView = (v: View) =>
    goto(routes.sources({ view: v === 'resources' ? null : v }), { reset: false });

  const PAGE = 50;
  let filter = $state('');
  let kind = $state<'' | 'source' | 'vocabulary' | 'dataset'>('');
  let limit = $state(PAGE);
  const matching = $derived.by(() => {
    const q = filter.trim().toLowerCase();
    return sourceCatalog.resources.filter(
      (r) =>
        (!kind || r.kind === kind) &&
        (!q || r.id.toLowerCase().includes(q) || r.title.toLowerCase().includes(q)),
    );
  });
  const rows = $derived(matching.slice(0, limit));

  // Each usage read walks the manifests of every dataset. The table asks for the rows it
  // shows, and the figures over all of a large catalog wait for a request.
  const all = $derived(sourceCatalog.resources.map((r) => r.id));
  let everything = $state(false);
  const wanted = $derived(everything || all.length <= PAGE ? all : rows.map((r) => r.id));
  $effect(() => sourceCatalog.readUsage(wanted));
  const usages = $derived(sourceCatalog.usages(all));
  const figures = $derived(storageFigures(usages));
  const datasets = $derived(usageByDataset(usages));
  const reading = $derived(wanted.some((id) => sourceCatalog.usage(id).loading));
  const failures = $derived(wanted.filter((id) => sourceCatalog.usage(id).error !== null).length);

  const active = $derived(taskFeed.tasks.filter(isSourceTask).filter(taskActive).length);
  const canRegister = $derived((sourceCatalog.access?.create ?? []).length > 0);
  const canLoad = $derived(sourceCatalog.resources.some((r) => allows(r, 'load')));
  let registering = $state(false);
  let loading = $state(false);
  // a lost grant closes the dialog for good, so that a later grant does not bring it back
  $effect(() => {
    if (!canRegister) registering = false;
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
            run: () => void (registering = true),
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
        <button class="btn primary" data-primary onclick={() => (registering = true)}>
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
      { id: 'datasets', label: 'By dataset' },
      { id: 'tasks', label: 'Tasks', count: active || null },
    ]}
  />

  <div class="view" role="tabpanel" id="panel-{view}" aria-labelledby="tab-{view}">
    {#if view === 'tasks'}
      <SourceTaskPanel limit={50} />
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
        <div class="page-context">
          <label class="form-row"
            >Filter <input
              class="input"
              type="search"
              bind:value={filter}
              oninput={() => (limit = PAGE)}
              placeholder="ID or title"
            /></label
          >
          <label class="form-row"
            >Kind
            <select class="select" bind:value={kind} onchange={() => (limit = PAGE)}>
              <option value="">All</option>
              <option value="source">Sources</option>
              <option value="vocabulary">Vocabularies</option>
              <option value="dataset">Datasets</option>
            </select></label
          >
        </div>
        <section class="panel" aria-label="Resources">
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
                        >{r.license ?? 'Unknown'}
                        {#if r.licenseClass === 'restricted' && !r.acceptance}<span
                            class="badge warn">terms not accepted</span
                          >{/if}</td
                      >
                      <td class="num">{read.data ? fmtInt(read.data.bindings.length) : blank}</td>
                      <td class="num">{read.data ? fmtBytes(read.data.logicalBytes) : blank}</td>
                      <td class="num">{read.data ? fmtBytes(read.data.storedBytes) : blank}</td>
                      <td class="muted">{r.access.tier}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
            {#if matching.length > rows.length}
              <p class="note">
                Showing {fmtInt(rows.length)} of {fmtInt(matching.length)}.
                <button class="btn sm" onclick={() => (limit += PAGE)}>Show more</button>
              </p>
            {/if}
          {:else}
            <p class="panel-body faint">
              {all.length ? 'No resource matches.' : 'The catalog has no resources yet.'}
            </p>
          {/if}
        </section>
      {/if}
    {/if}
  </div>
</div>

{#if registering && canRegister}
  <RegisterDialog
    onclose={() => (registering = false)}
    ondone={(id) => {
      registering = false;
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
    overflow-wrap: anywhere;
  }
  .note {
    padding: var(--sp-2) 14px;
    border-top: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
</style>
