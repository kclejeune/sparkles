<script lang="ts">
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import {
    ApiError,
    runDashboardTarget,
    type DashboardPanel,
    type DashboardBindings,
    type DashboardTarget,
  } from '$lib/api';
  import { frame, transform, type Frame } from '$lib/dashboards';
  import Table from './Table.svelte';
  import Chart from './Chart.svelte';
  let {
    panel,
    ds,
    branch,
    bindings,
    at,
    local,
  }: {
    panel: DashboardPanel;
    ds: string;
    branch: string;
    bindings: DashboardBindings;
    at?: string;
    local: boolean;
  } = $props();
  let showTable = $state(false);
  type Read = {
    target: DashboardTarget;
    data?: Frame;
    error?: string;
    commit?: number;
    truncated?: boolean;
  };
  let results = $state.raw<Read[]>([]);
  $effect(() => {
    const ctl = new AbortController();
    const { signal } = ctl;
    results = [];
    if (!auth.reader || panel.kind === 'text') return;
    const targets = $state.snapshot(panel.targets);
    const limits = $state.snapshot(panel.limits);
    const context = { ds, branch, bindings, at };
    const timer = setTimeout(() => {
      const tasks = targets.map(async (target): Promise<Read> => {
        try {
          const r = await runDashboardTarget(
            context.ds,
            context.branch,
            target,
            context.bindings,
            limits,
            context.at,
            signal,
          );
          return {
            target,
            data: frame(r),
            commit: r.meta.commit,
            truncated: !!r.meta.truncated || r.meta.status === 'stopped',
          };
        } catch (e) {
          return {
            target,
            error:
              e instanceof ApiError && [401, 403, 404].includes(e.status)
                ? 'Access denied or target unavailable.'
                : 'Could not evaluate this target. Check the query and parameters.',
          };
        }
      });
      void Promise.all(tasks).then((r) => {
        if (!signal.aborted) results = r;
      });
    }, 250);
    return () => {
      clearTimeout(timer);
      ctl.abort();
    };
  });
  function openQuery(t: DashboardTarget) {
    app.setDataset(t.dataset || ds);
    app.queryBranch = t.branch || branch;
    app.queryAt = t.at || at || '';
    if (t.query) app.pendingQuery = { query: t.query };
    void goto(
      resolve('/query') +
        (t.kind === 'storedQuery' ? '?saved=' + encodeURIComponent(t.name ?? '') : ''),
    );
  }
</script>

{#if panel.kind === 'text'}
  {#each (panel.options?.content ?? '').split('\n') as line}
    {#if line.startsWith('# ')}<h2>{line.slice(2)}</h2>{:else if line.startsWith('## ')}<h3>
        {line.slice(3)}
      </h3>
    {:else}<p>
        {#each line.split('**') as part, i}{#if i % 2}<strong>{part}</strong
            >{:else}{part}{/if}{/each}
      </p>{/if}
  {/each}
{:else}
  {#if panel.kind !== 'table'}<button class="btn ghost sm" onclick={() => (showTable = !showTable)}
      >{showTable ? 'Chart' : 'Table view'}</button
    >{/if}
  {#each results as result}
    {@const t = result.target}
    <div class="row">
      <small
        >{t.refId} · {t.dataset || ds} / {t.branch || branch}
        {t.at || at ? '· Pinned ' + (t.at || at) : ''}
        {result.commit != null ? ' · Commit ' + result.commit : ''}
        {result.truncated ? ' · Truncated' : ''}</small
      >
      {#if t.kind !== 'view'}<button class="btn ghost sm" onclick={() => openQuery(t)}
          >Open in Query</button
        >{/if}
    </div>
    {#if result.error}<p role="status">{result.error}</p>{:else if result.data}
      {@const data = transform(result.data, panel.transforms)}
      {#if showTable || panel.kind === 'table'}<Table
          {data}
          ds={t.dataset || ds}
          branch={t.branch || branch}
        />{:else}<Chart {panel} {data} {local} />{/if}
    {/if}
  {:else}<p role="status">Loading…</p>{/each}
{/if}

<style>
  small {
    color: var(--text-2);
  }
  p {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .row {
    flex-wrap: wrap;
  }
  h2 {
    font-size: var(--fs-xl);
  }
  h3 {
    font-size: var(--fs-lg);
  }
</style>
