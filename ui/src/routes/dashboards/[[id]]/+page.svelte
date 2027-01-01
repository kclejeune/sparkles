<script lang="ts">
  import { page } from '$app/state';
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { confirmWrite } from '$lib/instances.svelte';
  import {
    listDashboards,
    readDashboard,
    saveDashboard,
    deleteDashboard,
    errorMessage,
    serverInfo,
    ApiError,
    type Dashboard,
    type DashboardIndex,
    type DashboardBindings,
    type DashboardPanel,
    type DashboardTime,
  } from '$lib/api';
  import { instant, initialTime, bindings, takePin, panelFor } from '$lib/dashboards';
  import Grid from '$lib/components/dashboards/Grid.svelte';
  import Explorer from '$lib/components/dashboards/Explorer.svelte';
  const ds = $derived(page.url.searchParams.get('ds') ?? app.current ?? '');
  const id = $derived(page.params.id ?? '');
  let viewsOpen = $state(false);
  let index = $state<DashboardIndex>(),
    doc = $state<Dashboard>(),
    etag = $state<string | null>(null),
    edit = $state(false),
    error = $state(''),
    busy = $state(false),
    reload = $state(0),
    message = $state(''),
    readOnly = $state(true);
  let time = $state<DashboardTime>({ ...initialTime }),
    resolved = $state.raw<DashboardBindings>(),
    inputs = $state<Record<string, string>>({});
  const summary = $derived(index?.dashboards.find((d) => d.id === id));
  const destination = (scope: string, slug = '') =>
    resolve('/dashboards/[[id]]', { id: slug || undefined }) + '?ds=' + encodeURIComponent(scope);
  function refresh() {
    error = '';
    try {
      resolved = bindings(time, doc?.parameters, inputs);
    } catch (e) {
      error = errorMessage(e);
      resolved = undefined;
    }
  }
  function add(p: DashboardPanel) {
    if (!doc) return;
    p.grid.y = Math.max(0, ...doc.panels.map((p) => p.grid.y + p.grid.h));
    doc.panels.push(p);
  }
  function create(copy = false) {
    if (!index) return;
    doc =
      copy && doc
        ? { ...doc, id: doc.id + '-copy', title: doc.title + ' copy' }
        : {
            version: 1,
            scope: ds ? 'dataset' : 'server',
            id: '',
            title: 'Untitled dashboard',
            defaultDataset: ds || app.current || undefined,
            defaultBranch: 'main',
            panels: [],
          };
    doc.visibility = index.canCreatePrivate ? 'private' : doc.scope;
    etag = null;
    edit = true;
    refresh();
  }
  $effect(() => {
    void reload;
    const who = auth.reader,
      scope = ds,
      slug = id,
      pinning = page.url.searchParams.get('pin'),
      ctl = new AbortController();
    index = undefined;
    doc = undefined;
    error = '';
    edit = false;
    message = '';
    inputs = {};
    etag = null;
    time = { ...initialTime };
    readOnly = true;
    if (!who) return;
    void Promise.all([
      listDashboards(scope, ctl.signal),
      slug ? readDashboard(scope, slug, ctl.signal) : undefined,
      serverInfo(),
    ])
      .then(([list, saved, status]) => {
        if (ctl.signal.aborted) return;
        readOnly = !!(status.readOnly || status.capabilities?.config?.lockConfig);
        index = list;
        if (saved) {
          doc = saved.doc;
          etag = saved.etag;
          time = { ...initialTime, ...doc.time };
          refresh();
        }
        if (pinning) {
          const p = takePin(scope, slug);
          if (p && !readOnly) {
            if (!saved) create();
            edit = true;
            add(p);
          }
        }
      })
      .catch((e) => {
        if (!ctl.signal.aborted) error = errorMessage(e);
      });
    return () => ctl.abort();
  });
  $effect(() => {
    const interval = doc?.refresh;
    if (interval?.mode !== 'interval' || edit || time.at) return;
    const timer = setInterval(
      () => {
        if (!document.hidden) refresh();
      },
      1000 * (interval.intervalSec ?? 30),
    );
    return () => clearInterval(timer);
  });
  function step(dir: number) {
    const now = Date.now(),
      a = instant(time.from, now, time.timezone === 'local'),
      b = instant(time.to, now, time.timezone === 'local'),
      d = (b - a) * dir;
    if (!(b > a)) return;
    time.from = new Date(a + d).toISOString();
    time.to = new Date(b + d).toISOString();
    refresh();
  }
  async function save(remove = false) {
    if (!doc || !confirmWrite((remove ? 'Delete ' : 'Save ') + doc.title + '?')) return;
    busy = true;
    const signal = auth.tenure;
    try {
      if (remove && etag) await deleteDashboard(ds, doc.id, etag, signal);
      else {
        doc.time = { ...time };
        if (doc.visibility !== 'private') delete (doc as Dashboard & { owner?: string }).owner;
        await saveDashboard(ds, doc, etag, message, signal);
      }
      if (signal.aborted) return;
      await goto(destination(ds, remove ? '' : doc.id));
      reload++;
    } catch (e) {
      error =
        e instanceof ApiError && e.status === 412
          ? 'This dashboard changed. Reload it or save a copy.'
          : errorMessage(e);
    } finally {
      busy = false;
    }
  }
</script>

<svelte:head><title>{doc?.title ?? 'Dashboards'} | Sparkles</title></svelte:head>
<div class="page-container">
  <header class="row">
    <h1><a href={destination(ds)}>Dashboards</a></h1>
    <label
      >Scope <select
        class="select"
        value={ds}
        onchange={(e) => goto(destination(e.currentTarget.value))}
      >
        <option value="">Server</option>{#each app.datasets as d}<option value={d.name}
            >{d.name}</option
          >{/each}
      </select></label
    >
    <span class="spacer"></span>
    {#if index && !readOnly}
      {#if !doc && (index.canCreatePrivate || index.canWrite)}<button
          class="btn primary"
          onclick={() => create()}>New dashboard</button
        >
      {:else if doc}
        {#if !edit && summary?.writable}<button class="btn" onclick={() => (edit = true)}
            >Edit dashboard</button
          >{/if}
        {#if etag && (index.canCreatePrivate || index.canWrite)}<button
            class="btn"
            onclick={() => create(true)}>Save copy</button
          >{/if}
        {#if edit}
          <button class="btn" onclick={() => reload++}>Cancel</button>
          <button
            class="btn primary"
            disabled={busy || !doc.id || !doc.title}
            onclick={() => save()}>Save</button
          >
          {#if etag}<button class="btn danger" disabled={busy} onclick={() => save(true)}
              >Delete</button
            >{/if}
        {/if}
      {/if}
    {/if}
  </header>
  {#if error}<div role="alert">
      {error} <button class="btn sm" onclick={() => reload++}>Reload</button>
    </div>{/if}
  {#if doc && index}
    {#if edit}
      <div class="row settings">
        <label>Title<input class="input" bind:value={doc.title} /></label>
        <label
          >Identifier<input
            class="input"
            disabled={!!etag}
            bind:value={doc.id}
            placeholder="service-health"
          /></label
        >
        <label
          >Visibility<select class="select" bind:value={doc.visibility}>
            {#if index.canCreatePrivate && (!etag || summary?.visibility === 'private')}<option
                value="private">Private</option
              >{/if}
            {#if index.canWrite}<option value={doc.scope}>{doc.scope}</option>{/if}</select
          ></label
        >
        <label>Change message<input class="input" bind:value={message} /></label>
        <button
          class="btn"
          disabled={doc.panels.length >= 64}
          onclick={() =>
            add(
              panelFor({
                refId: 'A',
                kind: 'sparql',
                query: 'SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 100',
              }),
            )}>Add panel</button
        >
      </div>
    {:else}<h2>{doc.title}</h2>
      <span class="faint"
        >{summary?.source} · {summary?.visibility} · Revision {summary?.version}</span
      >{/if}
    <div class="row settings">
      <select
        class="select"
        aria-label="Time preset"
        value=""
        onchange={(e) => {
          time.from = 'now-' + e.currentTarget.value;
          time.to = 'now';
          e.currentTarget.value = '';
          refresh();
        }}
      >
        <option disabled value="">Time range</option
        >{#each ['5m', '15m', '1h', '6h', '24h', '7d', '30d'] as preset}<option value={preset}
            >Last {preset}</option
          >{/each}</select
      >
      <button class="btn sm" aria-label="Previous time window" onclick={() => step(-1)}>←</button>
      <label>From<input class="input" bind:value={time.from} /></label><label
        >To<input class="input" bind:value={time.to} /></label
      >
      <button class="btn sm" aria-label="Next time window" onclick={() => step(1)}>→</button>
      <select class="select" aria-label="Timezone" bind:value={time.timezone}
        ><option value="utc">UTC</option><option value="local">Local</option></select
      >
      <label>Pin<input class="input" placeholder="commit:42" bind:value={time.at} /></label>
      {#each doc.parameters ?? [] as p}
        {#if !p.hideInBar}<label
            >{p.label || p.name}<input
              class="input"
              placeholder={String(p.default ?? '')}
              bind:value={inputs[p.name]}
            /></label
          >{/if}
      {/each}
      <button class="btn" onclick={refresh}>Refresh</button>
    </div>
    {#if resolved}<Grid
        bind:doc
        {edit}
        ds={doc.defaultDataset || ds}
        branch={doc.defaultBranch || 'main'}
        bindings={resolved}
        at={time.at}
        local={time.timezone === 'local'}
      />{/if}
    {#if !doc.panels.length}<p class="faint">Add a panel or pin a view to get started.</p>{/if}
  {:else if index}
    <div class="boards">
      {#each index.dashboards as d}
        <a class="board" href={destination(ds, d.id)}
          ><strong>{d.title}</strong><span class="faint"
            >{d.visibility} · {d.source} · Revision {d.version}</span
          ></a
        >
      {:else}<p class="faint">No dashboards in this scope.</p>{/each}
    </div>
  {/if}
  {#if ds && auth.reader}<details bind:open={viewsOpen}>
      <summary>Views and authoring</summary>{#if viewsOpen}{#key ds}<Explorer
            name={ds}
            canEdit={!readOnly && auth.confirmed(ds, 'admin')}
          />{/key}{/if}
    </details>{/if}
</div>

<style>
  .page-container {
    overflow: auto;
    min-height: 0;
    padding: var(--sp-5);
  }
  .row {
    flex-wrap: wrap;
    gap: var(--sp-2-5);
    margin-block: var(--sp-3);
  }
  h1 {
    font-size: var(--fs-xl);
    font-weight: 600;
  }
  h2 {
    font-size: var(--fs-lg);
    font-weight: 600;
  }
  label {
    display: flex;
    gap: var(--sp-1-5);
    align-items: center;
  }
  input {
    max-width: 14rem;
  }
  .settings {
    padding: var(--sp-3);
    background: var(--surface-3);
    border-radius: var(--r-lg);
  }
  .boards {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 240px), 1fr));
    gap: var(--sp-3);
    margin-block: var(--sp-6);
  }
  .board {
    display: grid;
    gap: var(--sp-3);
    padding: var(--sp-4);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
  }
  details {
    margin-top: var(--sp-6);
    border-top: 1px solid var(--border);
    padding-top: var(--sp-3);
  }
  summary {
    cursor: pointer;
    font-weight: 600;
  }
</style>
