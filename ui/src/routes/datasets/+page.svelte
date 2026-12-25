<script lang="ts">
  import PageActions from '$components/PageActions.svelte';
  import { resolve } from '$app/paths';
  import { goto, replaceState } from '$app/navigation';
  import { page } from '$app/state';
  import { onMount, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { fmtInt, fmtRelative } from '$lib/format';
  import { useCommands } from '$lib/launcher.svelte';
  import DatasetDialogs from '$components/DatasetDialogs.svelte';
  import DemoDatasetDialog from '$components/DemoDatasetDialog.svelte';
  import Icon from '$components/Icon.svelte';
  import TaskList from '$components/TaskList.svelte';

  let created = $state<{ name: string; who: typeof auth.who } | null>(null);
  let createOpen = $state(false);
  let demoOpen = $state(false);
  let demoChoice = $state<string | null>(null);
  let deleteTarget = $state<string | null>(null);
  let refreshing = $state(false);
  let checkingPermissions = $state(false);
  const canCreate = $derived(auth.who !== null && auth.hasServer('server-admin'));

  async function refresh() {
    refreshing = true;
    await app.refreshDatasets();
    refreshing = false;
  }

  async function retryPermissions() {
    checkingPermissions = true;
    await auth.load();
    auth.guard();
    checkingPermissions = false;
  }

  function openDemo(choice: string | null = null) {
    demoChoice = choice;
    demoOpen = true;
  }

  onMount(refresh);

  // `?new=1` (the palette's "New dataset…", from this page or another) opens the dialog once,
  // and `?demo=1` or `?demo=geo-demo` opens the demo datasets, on that one when it is named
  $effect(() => {
    const demo = page.url.searchParams.get('demo');
    if (!auth.who || (demo === null && !page.url.searchParams.has('new'))) return;
    untrack(() => {
      if (demo !== null) openDemo(demo);
      else if (canCreate) createOpen = true;
      const url = new URL(page.url);
      url.searchParams.delete('new');
      url.searchParams.delete('demo');
      try {
        replaceState(url, page.state);
      } catch {
        history.replaceState(history.state, '', url);
      }
    });
  });

  useCommands(() => [
    {
      id: 'datasets.refresh',
      label: 'Refresh the dataset list',
      icon: 'refresh',
      run: () => refresh(),
    },
    {
      id: 'datasets.demo',
      label: 'Load a demo dataset…',
      icon: 'database',
      run: () => openDemo(),
    },
  ]);

  const detail = (name: string) => resolve('/datasets/[name]', { name });
  const total = $derived(app.datasets.reduce((a, d) => a + d.quads, 0));
</script>

<svelte:head><title>Datasets | Sparkles</title></svelte:head>

<div class="page-container">
  <header class="page-head">
    <div>
      <h1>Datasets</h1>
      <p class="muted">
        {app.datasets.length} dataset{app.datasets.length === 1 ? '' : 's'}, {fmtInt(total)} quads in
        total
      </p>
    </div>
    <PageActions>
      <button class="btn" onclick={refresh} disabled={refreshing}>
        <Icon name="refresh" size={14} /> Refresh
      </button>
      {#if auth.hasServer('server-admin')}
        <a class="btn" href={resolve('/admin/sources')}>Sources</a>
      {/if}
      {#if canCreate}
        <button class="btn primary" data-primary onclick={() => (createOpen = true)}
          ><Icon name="plus" size={14} /> New dataset</button
        >
      {/if}
    </PageActions>
  </header>

  {#if auth.loaded && !auth.who && auth.error}
    <div class="error-box">
      <p role="alert"><strong>Could not load permissions.</strong> {auth.error}</p>
      <button class="btn" onclick={retryPermissions} disabled={checkingPermissions}>
        {checkingPermissions ? 'Loading permissions…' : 'Retry loading permissions'}
      </button>
    </div>
  {/if}

  {#if created && created.who === auth.who}
    <p>
      <a class="btn primary" href={resolve('/datasets/[name]', { name: created.name }) + '#upload'}
        >Import data into {created.name}</a
      >
    </p>
  {/if}
  {#if app.datasetsError}
    <div class="error-box"><strong>Could not load datasets.</strong> {app.datasetsError}</div>
  {/if}

  {#if app.datasets.length > 0}
    <p class="demo muted">
      <button class="btn sm" onclick={() => openDemo()}
        ><Icon name="database" size={13} /> Load a demo dataset</button
      >
      Sample data with starter queries, for a first look at Sparkles.
    </p>
  {/if}

  {#if !(app.datasetsError && app.datasets.length === 0)}
    <section class="panel">
      {#if app.datasetsLoaded && app.datasets.length === 0}
        <div class="empty">
          <Icon name="database" size={24} />
          <p>No datasets yet.</p>
          {#if canCreate}
            <button class="btn primary" onclick={() => (createOpen = true)}
              ><Icon name="plus" size={14} /> Create your first dataset</button
            >
          {/if}
          <button class="btn" onclick={() => openDemo()}>Load a demo dataset</button>
        </div>
      {:else}
        <div class="table-scroll">
          <table class="data">
            <thead>
              <tr>
                <th>Name</th>
                <th>Storage</th>
                <th class="num">Quads</th>
                <th title="Head commit and when it was made">Head</th>
                <th>Reasoning</th>
                <th class="endpoint">Endpoint</th>
                <th></th>
              </tr>
            </thead>
            <tbody>
              {#each app.datasets as d (d.name)}
                <tr class:current={d.name === app.current}>
                  <td>
                    <a class="name" href={detail(d.name)}>{d.name}</a>
                    {#if d.name === app.current}<span class="badge spark">selected</span>{/if}
                    {#if d.declared}<span class="badge" title={api.DECLARED_TEXT}>declared</span
                      >{/if}
                  </td>
                  <td class="muted">{d.type === 'mem' ? 'In-memory' : 'Persistent'}</td>
                  <td class="num">{fmtInt(d.quads)}</td>
                  <td>
                    {#if d.head != null}
                      <span class="mono" title={d.modified}>commit {d.head}</span>
                      {#if d.modified}<span class="faint">, {fmtRelative(d.modified)}</span>{/if}
                    {:else}
                      <span class="faint">—</span>
                    {/if}
                  </td>
                  <td>
                    {#if d.reasoning}
                      <span class="badge ok">{d.reasoning.profile}</span>
                      <span class="faint"
                        >+{fmtInt(d.reasoning.inferred)} inferred, {fmtRelative(
                          d.reasoning.at,
                        )}</span
                      >
                    {:else}
                      <span class="faint">off</span>
                    {/if}
                  </td>
                  <td class="endpoint"
                    ><span class="mono faint">{d.endpoints?.query ?? `/${d.name}/sparql`}</span></td
                  >
                  <td class="actions">
                    <div class="cell-actions">
                      <button
                        class="btn sm"
                        onclick={() => {
                          app.setDataset(d.name);
                          goto(resolve('/query'));
                        }}><Icon name="query" size={13} /><span class="lbl">Query</span></button
                      >
                      <a class="btn sm" href={detail(d.name)}>Details</a>
                      {#if auth.can(d.name, 'admin')}
                        <button
                          class="btn sm icon danger"
                          aria-label="Delete {d.name}"
                          title={d.declared ? api.DECLARED_TEXT : `Delete ${d.name}`}
                          disabled={d.declared === true}
                          onclick={() => (deleteTarget = d.name)}
                        >
                          <Icon name="trash" size={13} />
                        </button>
                      {/if}
                    </div>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    </section>
  {/if}

  <section class="panel" id="tasks" tabindex="-1">
    <div class="panel-head"><h2>Recent tasks</h2></div>
    <div class="panel-body"><TaskList ondone={() => app.refreshDatasets()} /></div>
  </section>
</div>

<DatasetDialogs
  bind:createOpen
  bind:deleteTarget
  oncreated={(name) => {
    created = { name, who: auth.who };
    void app.refreshDatasets();
  }}
/>
<DemoDatasetDialog bind:open={demoOpen} choice={demoChoice} />

<style>
  .demo {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
    margin: 0;
    font-size: var(--fs-sm);
  }
  .name {
    font-weight: 600;
    color: var(--text);
    margin-right: 6px;
  }
  .actions {
    text-align: right;
    white-space: nowrap;
  }
  a.btn {
    text-decoration: none;
  }
  table.data td {
    height: 40px;
  }
  /* the endpoint follows from the name; below 1000 px the row keeps its actions instead */
  @media (max-width: 1000px) {
    .endpoint {
      display: none;
    }
  }
  @media (max-width: 760px) {
    table.data th:nth-child(5),
    table.data td:nth-child(5),
    table.data th:nth-child(2),
    table.data td:nth-child(2),
    table.data th:nth-child(4),
    table.data td:nth-child(4) {
      display: none;
    }
  }
</style>
