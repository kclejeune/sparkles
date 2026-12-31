<script lang="ts">
  import { confirmWrite } from '$lib/instances.svelte';
  import { onDestroy, untrack } from 'svelte';
  import { json, errorMessage } from '$lib/api';
  import { retryKey } from '$lib/dataset-operations';
  import { listRunning, type RunningQuery } from '$lib/running-queries';
  import RunningPlanDialog from './RunningPlanDialog.svelte';
  import RunningQueryProgress from './RunningQueryProgress.svelte';
  import ViewsPanel from './ViewsPanel.svelte';
  let {
    name,
    admin,
    readOnly,
    head,
  }: { head?: number; name: string; admin: boolean; readOnly: boolean } = $props();
  type Run = {
    id: string;
    definition: string;
    kind: string;
    state: string;
    attempts: number;
    reason?: string;
  };
  type Delivery = {
    id: string;
    run: string;
    destination: string;
    eventType: string;
    state: string;
    attempts: number;
    possibleDuplicate: boolean;
  };
  const enc = encodeURIComponent;
  const root = $derived('/api/v1/datasets/' + enc(name) + '/jobs');
  let tab = $state(''),
    error = $state(''),
    busy = $state(false);
  let jobs = $state<Run[]>([]),
    deliveries = $state<Delivery[]>([]),
    queries = $state<RunningQuery[]>([]),
    watched = $state<RunningQuery | null>(null);
  let cursor = $state<number>(),
    more = $state(false),
    detail = $state<Run>();
  let ctl: AbortController | undefined;
  async function load(next = false) {
    ctl?.abort();
    const c = (ctl = new AbortController());
    const opts = { signal: c.signal, cache: 'no-store' as const };
    busy = true;
    error = '';
    try {
      if (tab === 'Running queries') {
        const rows = await listRunning(name, c.signal);
        if (!c.signal.aborted) queries = rows;
      } else if (tab === 'Jobs') {
        const page = await json<{ runs: Run[]; nextCursor?: number }>(
          root + '?limit=50' + (next ? '&cursor=' + cursor : ''),
          opts,
        );
        if (c.signal.aborted) return;
        jobs = next ? [...jobs, ...page.runs] : page.runs;
        cursor = page.nextCursor;
        more = cursor != null;
        if (detail) await inspect(detail.id, c);
      } else if (tab === 'Deliveries') {
        const rows = await json<Delivery[]>(
          root + '/deliveries?limit=50' + (next ? '&after=' + enc(deliveries.at(-1)!.id) : ''),
          opts,
        );
        if (c.signal.aborted) return;
        deliveries = next ? [...deliveries, ...rows] : rows;
        more = rows.length === 50;
      }
    } catch (e) {
      if (!c.signal.aborted) error = errorMessage(e);
    } finally {
      if (!c.signal.aborted) busy = false;
    }
  }
  async function inspect(id: string, c = ctl) {
    busy = true;
    error = '';
    try {
      const run = await json<Run>(root + '/' + enc(id), { signal: c?.signal, cache: 'no-store' });
      if (!c?.signal.aborted) detail = run;
    } catch (e) {
      if (!c?.signal.aborted) error = errorMessage(e);
    } finally {
      if (!c?.signal.aborted) busy = false;
    }
  }
  async function act(label: string, path: string, body?: object, method = 'POST') {
    if (!confirmWrite(label + '?')) return;
    const owner = ctl;
    busy = true;
    error = '';
    try {
      await json(path, {
        method,
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      });
      if (owner === ctl) await load();
    } catch (e) {
      if (owner === ctl) error = errorMessage(e);
    } finally {
      if (owner === ctl) busy = false;
    }
  }
  function retry(id: string) {
    const path = root + '/' + enc(id) + '/retry';
    void act('Retry job ' + id, path, { idempotencyKey: retryKey(id) });
  }
  $effect(() => {
    const selected = tab;
    untrack(() => {
      ctl?.abort();
      detail = undefined;
      more = false;
      error = '';
      busy = false;
      if (selected && selected !== 'Views') void load();
    });
    if (selected === 'Running queries') {
      const timer = setInterval(() => {
        if (!busy && !document.hidden) void load();
      }, 5000);
      return () => clearInterval(timer);
    }
  });
  onDestroy(() => ctl?.abort());
</script>

<section class="panel">
  <div class="panel-head"><h2>Dataset activity</h2></div>
  <div class="panel-body">
    <div class="row">
      {#each ['Running queries', 'Views', ...(admin ? ['Jobs', 'Deliveries'] : [])] as section}
        <button
          class="btn sm"
          aria-pressed={tab === section}
          onclick={() => (tab = tab === section ? '' : section)}>{section}</button
        >
      {/each}
      {#if tab && tab !== 'Views'}<button
          class="btn sm ghost"
          disabled={busy}
          onclick={() => load()}>Refresh</button
        >{/if}
    </div>
    {#if error}<p role="alert">{error}</p>{/if}
    {#if tab === 'Views'}
      <ViewsPanel {name} {head} canEdit={admin && !readOnly} />
    {:else if tab === 'Running queries'}
      {#each queries as q (q.registration)}
        <div class="row">
          <code>{q.id}</code>
          {q.principal} · {q.branch} · {q.state}
          <RunningQueryProgress query={q} />
          <button class="btn sm" onclick={() => (watched = q)}>Live plan</button>
          <button
            class="btn sm"
            disabled={busy || q.state === 'cancelling'}
            onclick={() =>
              act(
                'Cancel query ' + q.id,
                '/api/v1/server/queries/' + enc(q.id) + '?registration=' + enc(q.registration),
                undefined,
                'DELETE',
              )}>Cancel query</button
          >
        </div>
      {:else}{#if !busy && !error}<p>No running queries.</p>{/if}{/each}
    {:else if tab === 'Jobs'}
      {#each jobs as job (job.id)}
        <div class="row">
          <button class="btn sm ghost" disabled={busy} onclick={() => inspect(job.id)}
            >{job.definition}</button
          >
          <code>{job.id}</code>
          {job.kind} · {job.state} · {job.attempts} attempts
          {#if !readOnly}
            {#if ['failed', 'cancelled'].includes(job.state)}
              <button class="btn sm" disabled={busy} onclick={() => retry(job.id)}>Retry job</button
              >
            {:else if job.state !== 'succeeded'}
              <button
                class="btn sm"
                disabled={busy}
                onclick={() => act('Cancel job ' + job.id, root + '/' + enc(job.id) + '/cancel')}
                >Cancel job</button
              >
            {/if}{/if}
        </div>
      {:else}{#if !busy && !error}<p>No durable jobs.</p>{/if}{/each}
    {:else if tab === 'Deliveries'}
      {#each deliveries as d (d.id)}
        <details>
          <summary
            >{d.eventType} → {d.destination} · {d.state} · {d.attempts} attempts {d.possibleDuplicate
              ? '· possible duplicate'
              : ''}</summary
          >
          <pre>{JSON.stringify(d, null, 2)}</pre>
          <button class="btn sm" disabled={busy} onclick={() => inspect(d.run)}>Inspect job</button>
          {#if !readOnly && ['paused', 'dead-letter'].includes(d.state)}
            <button
              class="btn sm"
              disabled={busy}
              onclick={() =>
                act(
                  'Retry delivery ' + d.id + ' (this may deliver a duplicate)',
                  root + '/deliveries/' + enc(d.id),
                  { discard: false },
                )}>Retry delivery</button
            >
          {/if}
        </details>
      {:else}{#if !busy && !error}<p>No deliveries.</p>{/if}{/each}
    {/if}
    {#if more}<button class="btn sm" disabled={busy} onclick={() => load(true)}>Load more</button
      >{/if}
    {#if detail}<h3>Job status · {detail.state}</h3>
      <pre>{JSON.stringify(detail, null, 2)}</pre>{/if}
  </div>
</section>
{#if watched}<RunningPlanDialog
    id={watched.id}
    registration={watched.registration}
    onclose={() => (watched = null)}
  />{/if}

<style>
  .row {
    flex-wrap: wrap;
    gap: 8px;
    margin-block: 6px;
  }
  pre {
    overflow: auto;
    max-height: 22rem;
  }
  code {
    overflow-wrap: anywhere;
  }
  summary {
    cursor: pointer;
    padding-block: 6px;
  }
</style>
