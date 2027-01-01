<script lang="ts">
  import { auth } from '$lib/auth.svelte';
  import { confirmWrite } from '$lib/instances.svelte';
  import { fmtBytes } from '$lib/format';
  import {
    branches,
    datasetRoot,
    errorMessage,
    request,
    json,
    runDashboardTarget,
    serverInfo,
    type ViewStatus,
    type DashboardTarget,
  } from '$lib/api';
  import { frame, infer, type Frame } from '$lib/dashboards';
  import Author from './Author.svelte';
  import Promote from './Promote.svelte';
  import Table from './Table.svelte';
  import LiveQuery from '../LiveQuery.svelte';
  let { name, canEdit }: { name: string; canEdit: boolean } = $props();
  let branch = $state('main'),
    choices = $state(['main']),
    views = $state<ViewStatus[]>([]),
    selected = $state(''),
    refresh = $state(0),
    error = $state(''),
    data = $state.raw<Frame>(),
    writing = $state(false),
    live = $state(false),
    locked = $state(false);
  const root = $derived(datasetRoot(name) + '/views');
  const detail = $derived(views.find((v) => v.name === selected));
  const target = $derived<DashboardTarget>({ kind: 'view', name: selected, branch, refId: 'A' });
  const editable = $derived(canEdit && !locked && auth.confirmed(name, 'admin'));
  $effect(() => {
    const ctl = new AbortController();
    void branches(name, ctl.signal)
      .then((r) => {
        if (!ctl.signal.aborted) choices = r.branches.map((b) => b.name);
      })
      .catch(() => {});
    void serverInfo()
      .then((r) => {
        if (!ctl.signal.aborted) locked = !!(r.readOnly || r.capabilities?.config?.lockConfig);
      })
      .catch(() => {});
    return () => ctl.abort();
  });
  $effect(() => {
    void refresh;
    const ctl = new AbortController();
    const signal = ctl.signal;
    error = '';
    views = [];
    live = false;
    if (auth.reader)
      void json<{ views: ViewStatus[] }>(root + '?branch=' + encodeURIComponent(branch), {
        signal,
        cache: 'no-store',
      })
        .then((v) => {
          if (!signal.aborted) views = v.views;
        })
        .catch((e) => {
          if (!signal.aborted) error = errorMessage(e);
        });
    return () => ctl.abort();
  });
  $effect(() => {
    data = undefined;
    const ctl = new AbortController();
    if (detail && detail.state !== 'building' && !writing) {
      void runDashboardTarget(
        name,
        branch,
        target,
        { parameters: {}, values: {} },
        { maxRows: 10000 },
        undefined,
        ctl.signal,
      )
        .then((r) => {
          if (!ctl.signal.aborted) data = frame(r);
        })
        .catch(() => {
          if (!ctl.signal.aborted) error = 'View data unavailable for this branch or caller.';
        });
    }
    return () => ctl.abort();
  });
  async function manage(remove: boolean) {
    if (!confirmWrite((remove ? 'Delete ' : 'Rebuild ') + selected + '?')) return;
    try {
      await request(root + '/' + encodeURIComponent(selected) + (remove ? '' : '/rebuild'), {
        method: remove ? 'DELETE' : 'POST',
        signal: auth.tenure,
      });
      if (remove) selected = '';
      refresh++;
    } catch (e) {
      error = errorMessage(e);
    }
  }
</script>

<div class="row">
  <h3>Incremental views</h3>
  <label
    >Branch <select
      class="select"
      bind:value={branch}
      onchange={() => {
        selected = '';
        writing = false;
      }}
      >{#each choices as b}<option>{b}</option>{/each}</select
    ></label
  >
  <button class="btn sm" onclick={() => refresh++}>Refresh views</button>
  {#if editable}<button
      class="btn sm"
      onclick={() => {
        selected = '';
        writing = true;
      }}>New view</button
    >{/if}
</div>
<div class="row">
  {#each views as v (v.name)}<button
      class="btn sm"
      aria-pressed={selected === v.name}
      onclick={() => {
        error = '';
        selected = v.name;
        writing = false;
        live = false;
      }}>{v.name} · {v.state}</button
    >{:else}<span class="faint">No views on this branch.</span>{/each}
</div>
{#if error}<p role="alert">{error}</p>{/if}
{#if writing && editable}
  <button class="btn sm" onclick={() => (writing = false)}>Cancel</button>
  {#key selected}<Author
      ds={name}
      {branch}
      initial={detail?.definition.query ?? 'SELECT ?s ?p ?o WHERE { ?s ?p ?o }'}
      existing={detail}
      done={(v) => {
        selected = v.name;
        writing = false;
        refresh++;
      }}
    />{/key}
{:else if detail}
  <div class="row">
    <strong>{detail.name}</strong><span class="badge">{detail.state}</span>
    {#if detail.commit != null}Commit {detail.commit} · {detail.commits ?? 0} commits behind{:else}Lag
      pending{/if}
    {#if detail.rows != null}
      · {detail.rows} rows{/if}
    {#if detail.stateBytes != null}
      · {fmtBytes(detail.stateBytes)} of {fmtBytes(detail.definition.memoryBytes ?? 268435456)}{/if}
    {detail.evaluation ?? ''}
    {detail.evaluationReason ?? ''}
    {detail.reason ?? detail.error ?? ''}
    {#if detail.outputGraph}<code>{detail.outputGraph}</code>{/if}
  </div>
  <p>
    Maintained on {detail.definition.branches?.join(', ') ?? 'main'} · {detail.definition
      .maintenance} · provenance {detail.definition.provenance}
  </p>
  <details>
    <summary>Definition</summary>
    <pre>{detail.definition.query ?? detail.definition.storedQuery}</pre>
  </details>
  <div class="row">
    {#if editable}<button class="btn sm" onclick={() => (writing = true)}>Edit definition</button
      ><button class="btn sm danger" onclick={() => manage(true)}>Delete</button>{/if}
    {#if canEdit}<button class="btn sm" onclick={() => manage(false)}>Rebuild</button>{/if}
    {#if data}<Promote ds={name} {branch} {target} kind={infer(data)} />{/if}
    {#if branch === 'main' && detail.definition.query}<button
        class="btn sm"
        onclick={() => (live = !live)}>{live ? 'Stop live results' : 'Start live results'}</button
      >{/if}
  </div>
  {#if live && detail.definition.query}<LiveQuery {name} query={detail.definition.query} />{/if}
  {#if data}<Table
      {data}
      ds={name}
      {branch}
      triples={!!detail.outputGraph || /\bconstruct\b/i.test(detail.definition.query ?? '')}
    />{/if}
{/if}

<style>
  .row {
    flex-wrap: wrap;
    margin-block: var(--sp-2-5);
  }
  pre {
    overflow: auto;
    max-height: 12rem;
  }
</style>
