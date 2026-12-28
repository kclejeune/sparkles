<script lang="ts">
  // One source task: its step, the bytes that arrived, the offset a transfer resumed from and
  // its outcome. The announcement for a screen reader changes with the step and not with
  // every byte count.
  import { sourceLeases } from '$lib/source-leases.svelte';
  import type { Retry } from '$lib/source-tasks.svelte';
  import { principalKey } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { fmtRelative } from '$lib/format';
  import { routes } from '$lib/routes';
  import {
    phaseText,
    resumedText,
    sourceError,
    sourceTaskLabel,
    taskOutcome,
    transferPercent,
    transferText,
  } from '$lib/sources';
  import { sourceUnauthorized, type SourceTask } from '$lib/sources-api';
  import { cancelTask } from '$lib/backups';
  import { taskActive, taskFeed } from '$lib/tasks.svelte';

  const lease = sourceLeases();
  let {
    task,
    cancellable = false,
    retry = null,
  }: {
    task: SourceTask;
    /** Whether the caller may stop the task. */
    cancellable?: boolean;
    /** Runs it again, when the caller may. */
    retry?: Retry | null;
  } = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);

  const active = $derived(taskActive(task));
  const at = $derived(task.detail?.progress);
  const percent = $derived(transferPercent(task));
  const transfer = $derived(transferText(task));
  const resumed = $derived(resumedText(task));
  const outcome = $derived(taskOutcome(task));

  /** Runs one action at a time, and only for a confirmed caller. */
  async function act(run: (check: () => void) => Promise<unknown>) {
    if (busy || auth.caller === null) return;
    const by = auth.caller;
    const { id, startedAt } = task;
    const cancel = active;
    const access = lease(
      () =>
        task.id === id &&
        task.startedAt === startedAt &&
        (cancel ? active && cancellable : !active && !!retry),
    );
    if (!access) return;
    busy = true;
    error = null;
    try {
      await run(access.beforeSend);
      if (cancel && access.stands()) await taskFeed.refresh();
    } catch (e) {
      if (principalKey(auth.who) === by) error = sourceError(e);
    } finally {
      busy = false;
    }
  }
</script>

<article class="task" data-state={task.state} aria-label="{sourceTaskLabel(task)}, task {task.id}">
  <div class="head">
    {#if active}<span class="spinner" aria-hidden="true"></span>{/if}
    <strong>{sourceTaskLabel(task)}</strong>
    {#if at?.resource}
      <a class="mono" href={routes.sourceVersion(at.resource, at.version)}
        >{at.resource} {at.version}</a
      >
    {/if}
    {#if task.dataset}
      <span class="muted"
        >into <a class="mono" href={routes.dataset(task.dataset, { tab: 'sources' })}
          >{task.dataset}</a
        ></span
      >
    {/if}
    <span
      class="badge {task.state === 'failed' ? 'danger' : task.state === 'done' ? 'ok' : ''}"
      data-testid="task-state">{task.state}</span
    >
    <span class="spacer"></span>
    <span class="faint small">{fmtRelative(task.startedAt)}</span>
    {#if cancellable && active}
      <button
        class="btn sm"
        disabled={busy || auth.caller === null}
        onclick={() => act((check) => cancelTask(task.id, check, sourceUnauthorized()))}
        >Cancel</button
      >
    {:else if retry && !active}
      <button
        class="btn sm"
        disabled={busy || auth.caller === null || auth.rechecking}
        onclick={() => act(retry)}>Retry</button
      >
    {/if}
  </div>
  {#if active}
    <p class="small" role="status">
      {phaseText(task)}{#if at && at.sources > 1}, file {at.source} of {at.sources}{/if}
    </p>
    {#if percent != null}
      <div
        class="bar"
        role="progressbar"
        aria-label="Bytes received"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={percent}
        aria-valuetext={transfer ?? undefined}
      >
        <span style:width="{percent}%"></span>
      </div>
    {/if}
  {/if}
  {#if transfer || resumed}
    <p class="small muted" data-testid="transfer">
      {[transfer, resumed].filter(Boolean).join('. ')}.
    </p>
  {/if}
  {#if outcome}<p class="small" class:bad={task.state === 'failed'}>{outcome}</p>{/if}
  {#if error}<p class="small bad" role="alert">{error}</p>{/if}
</article>

<style>
  .task {
    display: grid;
    gap: 6px;
    padding: var(--sp-3) 14px;
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
    min-width: 0;
  }
  a {
    overflow-wrap: anywhere;
  }
  p {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .small {
    font-size: var(--fs-sm);
  }
  .bad {
    color: var(--danger);
  }
  .bar {
    height: 6px;
    border-radius: 3px;
    background: var(--surface-3);
    overflow: hidden;
  }
  .bar span {
    display: block;
    height: 100%;
    background: var(--spark);
    transition: width 0.3s;
  }
  @media (prefers-reduced-motion: reduce) {
    .bar span {
      transition: none;
    }
  }
</style>
