<script lang="ts">
  import { page } from '$app/state';
  import { onDestroy, onMount, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { cancelTask } from '$lib/backups';
  import { splitTarget } from '$lib/branches';
  import { cloneDetail, cloneResultText } from '$lib/clone';
  import { fmtRelative, fmtRemaining } from '$lib/format';
  import { mayCancelSource } from '$lib/source-tasks.svelte';
  import { isSourceTask } from '$lib/sources';
  import { followTasks, mayCancelTask, taskActive, taskFeed, taskScope } from '$lib/tasks.svelte';

  let {
    dataset,
    ondone,
    limit = 12,
    refreshKey = 0,
    filter,
    empty = 'No tasks yet. Compact, backup, reasoning and full-text index jobs show up here.',
  }: {
    dataset?: string;
    /** Called when a task we saw running finishes. */
    ondone?: (t: api.Task) => void;
    limit?: number;
    /** Bump to force an immediate poll (e.g. right after starting a task). */
    refreshKey?: number;
    /** Only the tasks this accepts (e.g. backup kinds). */
    filter?: (t: api.Task) => boolean;
    /** What to say when there are none. */
    empty?: string;
  } = $props();

  let now = $state(Date.now());

  const taskId = $derived(page.url.searchParams.get('task'));
  // Branch tasks may record either the bare dataset name (with BranchScope) or `name@branch` (e.g. compaction).
  const matches = (t: api.Task) =>
    (!dataset || t.dataset === dataset || t.dataset === splitTarget(dataset).name) &&
    (!filter || filter(t));
  function taskLink(id: string | null) {
    const url = new URL(page.url.href);
    if (id) url.searchParams.set('task', id);
    else url.searchParams.delete('task');
    url.hash = 'tasks';
    return url.pathname + url.search + url.hash;
  }
  /** The selected task, and whose it is. */
  let selected = $state.raw<{ by: string; task: api.Task } | null>(null);
  const detail = $derived(selected?.by === taskScope() ? selected.task : null);
  let detailError = $state('');
  const listed = $derived(taskFeed.tasks.find((t) => t.id === taskId && matches(t)));
  $effect(() => {
    const id = taskId;
    const scope = dataset;
    const path = page.url.href;
    const current = listed;
    void refreshKey;
    const by = taskScope();
    // nobody is confirmed before the first answer, during a new read and after signing out
    const reads = auth.reader !== null;
    // the same caller keeps the task on the screen while it is read again
    const kept = untrack(() => (detail?.id === id && detail && matches(detail) ? detail : null));
    const task = current ?? kept;
    selected = task && { by, task };
    detailError = '';
    if (!id || current || !reads) return;
    let retired = false;
    const { tenure } = auth;
    const owns = () =>
      !retired && !tenure.aborted && dataset === scope && id === taskId && path === page.url.href;
    api.getTask(id).then(
      (t) => {
        if (!owns()) return;
        if (t.id === id && matches(t)) selected = { by, task: t };
        else detailError = 'This task belongs to a different target.';
      },
      (e) => {
        if (!owns()) return;
        selected = null;
        detailError = api.errorMessage(e);
      },
    );
    return () => {
      retired = true;
    };
  });

  const shown = $derived(taskFeed.tasks.filter(matches).slice(0, limit));
  const active = taskActive;
  /**
   * Cancelling needs admin on the task's dataset, or server-admin for server tasks. A source
   * task needs the catalog's grants on its sources instead.
   */
  const mayCancel = (t: api.Task) => (isSourceTask(t) ? mayCancelSource(t) : mayCancelTask(t));
  let cancelling = $state<Record<string, boolean>>({});

  let destroyed = false;
  onDestroy(() => (destroyed = true));
  async function cancel(t: api.Task) {
    const { tenure, caller } = auth;
    // the row was drawn for this list, which the page can replace before or after the press
    const scope = dataset;
    // and the feed can bring another state of the task, such as its end
    const listed = () => {
      const row = shown.find((x) => x.id === t.id && x.startedAt === t.startedAt);
      return dataset === scope && row !== undefined && mayCancel(row);
    };
    if (caller === null || cancelling[t.id] || !listed()) return;
    cancelling[t.id] = true;
    try {
      await cancelTask(t.id, () => {
        if (tenure.aborted || destroyed || !listed())
          throw new Error('The task, the list or the account changed, so nothing was sent.');
      });
      if (auth.caller === caller) toasts.push('info', `Cancelling ${t.kind}`, `Task ${t.id}`);
      if (!destroyed) await taskFeed.refresh();
    } catch (e) {
      if (auth.caller === caller) toasts.error(`Could not cancel task ${t.id}`, e);
    } finally {
      cancelling[t.id] = false;
    }
  }

  // the list comes from the one poller of /$/tasks (lib/tasks.svelte.ts); a bump of
  // refreshKey loads it now
  let lastKey = untrack(() => refreshKey);
  $effect(() => {
    if (refreshKey === lastKey) return;
    lastKey = refreshKey;
    void taskFeed.refresh();
  });

  $effect(() => {
    void dataset;
    void filter;
    return untrack(() => followTasks((t) => ondone?.(t), matches));
  });

  onMount(() => {
    // relative times only: no request
    const tick = setInterval(() => (now = Date.now()), 15_000);
    return () => {
      clearInterval(tick);
    };
  });
</script>

<div id="tasks">
  {#if taskId}
    <section aria-label="Selected task">
      <a href={taskLink(null)}>Close task</a>
      <p class="mono">Task {taskId}</p>
      {#if detailError}<p class="error-box">{detailError}</p>
      {:else if detail}
        <p>
          {detail.kind} · {detail.dataset || 'server'}
          {detail.target ? '→ ' + detail.target : ''} · {detail.state} · {detail.startedAt}
          {detail.finishedAt ?? ''}
        </p>
        <p>{detail.message ?? ''}</p>
        {#if detail.detail != null}<pre>{JSON.stringify(detail.detail, null, 2)}</pre>{/if}
      {:else}Loading task…{/if}
    </section>
  {/if}
</div>
{#if taskFeed.error}
  <div class="error-box">
    <strong>Could not load tasks.</strong> <span class="muted">{taskFeed.error}</span>
  </div>
{:else if taskFeed.loaded && shown.length === 0}
  <p class="faint none">{empty}</p>
{:else}
  <ul class="tasks">
    {#each shown as t (t.id)}
      <li class={t.state}>
        <span class="state" title={t.state}></span>
        <a class="kind" href={taskLink(t.id)} title="Task {t.id}">{t.kind}</a>
        {#if !dataset}
          <span class="ds mono" title={t.dataset ? t.target : 'Server task'}
            >{t.dataset || t.target || 'server'}</span
          >
        {/if}
        <span class="msg" title={t.message}>
          {#if t.state === 'running'}
            <span
              class="progress"
              role="progressbar"
              aria-label="{t.kind} progress"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={t.progress != null ? Math.round(t.progress * 100) : undefined}
              ><span style:width="{Math.round((t.progress ?? 0) * 100)}%"></span></span
            >
            <span class="faint"
              >{t.progress != null ? `${Math.round(t.progress * 100)}%` : 'running'}</span
            >
            {#if t.estimatedRemainingMs != null}
              <span class="faint">{fmtRemaining(t.estimatedRemainingMs)}</span>
            {/if}
            {#if t.message ?? t.phase}<span class="detail">{t.message ?? t.phase}</span>{/if}
          {:else if t.state === 'queued'}
            <span class="badge">queued</span>
            {#if t.message}<span class="detail">{t.message}</span>{/if}
          {:else}
            {@const how = t.state === 'done' ? cloneDetail(t) : null}
            {t.message ?? t.state}
            {#if how}<span class="faint">({cloneResultText(how)})</span>{/if}
          {/if}
        </span>
        {#if mayCancel(t)}
          <button
            class="btn sm"
            onclick={() => cancel(t)}
            disabled={cancelling[t.id]}
            aria-label="Cancel task {t.id} ({t.kind})">Cancel</button
          >
        {/if}
        <span class="when faint" title={t.finishedAt ?? t.startedAt}
          >{fmtRelative(t.finishedAt ?? t.startedAt, now)}</span
        >
      </li>
    {/each}
  </ul>
{/if}

<style>
  #tasks {
    overflow-wrap: anywhere;
  }
  pre {
    white-space: pre-wrap;
  }
  .none {
    padding: 4px 0;
    font-size: var(--fs-sm);
  }
  .tasks {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
  }
  li {
    display: grid;
    grid-template-columns: 10px 104px auto 1fr auto;
    align-items: center;
    gap: 10px;
    padding: 7px 0;
    border-bottom: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  li:last-child {
    border-bottom: 0;
  }
  .state {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--ok);
  }
  .running .state {
    background: var(--spark);
    animation: pulse 1s ease-in-out infinite;
  }
  .failed .state {
    background: var(--danger);
  }
  .failed .msg {
    color: var(--danger);
  }
  .queued .state {
    background: var(--text-3);
    animation: pulse 1.6s ease-in-out infinite;
  }
  .cancelled .state {
    background: var(--text-3);
  }
  .cancelled .msg {
    color: var(--text-3);
  }
  @keyframes pulse {
    50% {
      opacity: 0.35;
    }
  }
  .kind {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .detail {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .ds {
    color: var(--text-2);
  }
  .msg {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-2);
  }
  .progress {
    flex: 1;
    max-width: 200px;
    height: 5px;
    border-radius: 3px;
    background: var(--surface-3);
    overflow: hidden;
  }
  .progress span {
    display: block;
    height: 100%;
    background: var(--spark);
    transition: width 0.3s;
  }
  li:has(.ds) {
    grid-template-columns: 10px 104px auto 1fr auto;
  }
  li:not(:has(.ds)) {
    grid-template-columns: 10px 104px 1fr auto;
  }
  li:has(.ds):has(.btn) {
    grid-template-columns: 10px 104px auto 1fr auto auto;
  }
  li:not(:has(.ds)):has(.btn) {
    grid-template-columns: 10px 104px 1fr auto auto;
  }
</style>
