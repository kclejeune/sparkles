<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { cancelTask, followTask, isActive } from '$lib/backups';
  import { fmtRemaining } from '$lib/format';
  import { taskAudience } from '$lib/tasks.svelte';

  let {
    task,
    onfinish,
  }: {
    /** The task as the request that started it returned it. */
    task: api.Task;
    /** Called once when the task is no longer queued or running. */
    onfinish?: (t: api.Task) => void;
  } = $props();

  let current = $state<api.Task | null>(null);
  let error = $state<string | null>(null);
  let cancelling = $state(false);
  const t = $derived(current?.id === task.id ? current : task);
  const pct = $derived(t.progress != null ? Math.round(t.progress * 100) : null);
  /** `42% · ~14s remaining` */
  const timing = $derived(
    [pct != null ? `${pct}%` : '', fmtRemaining(t.estimatedRemainingMs)]
      .filter(Boolean)
      .join(' · '),
  );

  // The initial response can already be terminal. A parent can also write
  // the finished task back into this prop after polling completes.
  let finishedId: string | undefined;
  function finish(task: api.Task) {
    if (finishedId === task.id) return;
    finishedId = task.id;
    untrack(() => onfinish?.(task));
  }

  // Only the caller who was shown the task sees it, while they may, and nobody follows it while
  // the caller is read again.
  const taskId = $derived(task.id);
  const audience = $derived.by(() => {
    void taskId;
    return untrack(() => taskAudience(task));
  });
  const visible = $derived(audience());
  const follows = $derived(visible && auth.caller !== null);
  const polls = $derived(visible && auth.reader !== null);
  let retry = $state(0);
  $effect(() => {
    void retry;
    if (!isActive(task)) return finish(task);
    if (!polls) return;
    error = null;
    const ctl = new AbortController();
    const update = (x: api.Task) => {
      if (!ctl.signal.aborted) current = x;
    };
    followTask(task.id, update, { signal: ctl.signal }).then(
      (x) => {
        if (!ctl.signal.aborted) finish(x);
      },
      (e) => {
        if (!ctl.signal.aborted && !(e instanceof DOMException && e.name === 'AbortError'))
          error = api.errorMessage(e);
      },
    );
    return () => ctl.abort();
  });

  /** The task on the screen, which the view can replace a moment before it shows. */
  let shownId = untrack(() => taskId);
  $effect(() => {
    shownId = taskId;
  });
  let destroyed = false;
  onDestroy(() => (destroyed = true));

  async function cancel() {
    const { id } = t;
    const stoppable = () => follows && t.id === id && isActive(t) && t.cancellable;
    if (cancelling || id !== shownId || !stoppable()) return;
    const { tenure, caller } = auth;
    cancelling = true;
    try {
      await cancelTask(id, () => {
        if (tenure.aborted || destroyed || !stoppable())
          throw new Error('The task, the view or the account changed, so nothing was sent.');
      });
    } catch (e) {
      if (auth.caller === caller) toasts.error('Could not cancel the task', e);
    } finally {
      cancelling = false;
    }
  }
</script>

{#if visible}
  <div class="task {t.state}" aria-live="polite">
    <div class="row">
      <span class="state">
        {#if isActive(t)}<span class="spinner"></span>{/if}
        {t.state === 'queued'
          ? 'Queued'
          : t.state === 'running'
            ? 'Running'
            : t.state === 'done'
              ? 'Done'
              : t.state === 'cancelled'
                ? 'Cancelled'
                : 'Failed'}
      </span>
      <span class="faint mono small">task {t.id}</span>
      <span class="spacer"></span>
      {#if isActive(t) && t.cancellable}
        <button class="btn sm" onclick={cancel} disabled={cancelling || !follows}>Cancel</button>
      {/if}
    </div>
    {#if t.state === 'running'}
      <div
        class="bar"
        role="progressbar"
        aria-label="Progress"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={pct ?? undefined}
        aria-valuetext={timing || undefined}
      >
        <span style:width="{pct ?? 0}%"></span>
      </div>
      {#if timing}<p class="msg" aria-hidden="true">{timing}</p>{/if}
    {/if}
    {#if t.message ?? t.phase}<p class="msg">{t.message ?? t.phase}</p>{/if}
    {#if error}<p class="msg bad">Could not follow the task. {error}</p>
      <button class="btn sm" onclick={() => retry++}>Retry status</button>{/if}
  </div>
{/if}

<style>
  .task {
    display: grid;
    gap: 6px;
    padding: 10px 12px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
  }
  .state {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-weight: 600;
  }
  .done .state {
    color: var(--ok);
  }
  .failed .state,
  .bad {
    color: var(--danger);
  }
  .cancelled .state {
    color: var(--text-2);
  }
  .small {
    font-size: var(--fs-sm);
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
  .msg {
    margin: 0;
    font-size: var(--fs-sm);
    color: var(--text-2);
    overflow-wrap: anywhere;
  }
</style>
