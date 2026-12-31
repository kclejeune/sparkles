<script lang="ts">
  import { confirmWrite } from '$lib/instances.svelte';
  import * as api from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth, viewLeases } from '$lib/auth.svelte';
  import * as b from '$lib/backups';
  import { fmtRelative, fmtTime } from '$lib/format';
  import { LatestRun } from '$lib/supersede';
  import Modal from './Modal.svelte';

  let {
    repository = $bindable(null),
  }: {
    /** The repository whose locks to show; null closes the dialog. */
    repository?: string | null;
  } = $props();

  let locks = $state<b.LockInfo[] | null>(null);
  let error = $state<string | null>(null);
  let breaking = $state<string | null>(null);

  const runs = new LatestRun();
  const lease = viewLeases();

  async function load() {
    if (!repository || auth.lease(null, 'admin') === null) return;
    const owns = runs.claim('locks');
    try {
      const list = await b.listLocks(repository);
      if (!owns()) return;
      locks = list;
      error = null;
    } catch (e) {
      if (owns()) error = api.errorMessage(e);
    }
  }

  // one dialog serves every repository: a new one starts without the locks, the error and
  // the pending read of the one before
  $effect(() => {
    runs.abortAll();
    locks = null;
    error = null;
    if (!repository) return;
    void load();
    return () => runs.abortAll();
  });

  async function breakIt(l: b.LockInfo) {
    const shown = repository;
    if (!shown || breaking !== null) return;
    const warn = l.stale
      ? ''
      : '\n\nThis lock is not stale. Its holder may still be working, and breaking the lock can let garbage collection delete blobs the holder needs.';
    if (!confirmWrite(`Break the ${l.kind} ${l.operation} lock held by ${l.holder.host}?${warn}`))
      return;
    const access = lease(null, 'admin', () => repository === shown);
    if (!access) return;
    breaking = l.id;
    try {
      await b.breakLock(shown, l.id, access.beforeSend);
      if (access.mine()) toasts.push('success', 'Lock broken', l.id);
      if (access.stands()) await load();
    } catch (e) {
      if (access.mine()) toasts.error('Could not break the lock', e);
    } finally {
      breaking = null;
    }
  }
</script>

<Modal
  open={repository != null}
  title="Locks: {repository ?? ''}"
  width={640}
  onclose={() => (repository = null)}
>
  <p class="small muted">
    Backups, restores and verifications take shared locks. Garbage collection takes an exclusive
    lock while it deletes. A lock that is not refreshed for 30 minutes is stale and ignored.
  </p>
  {#if error}
    <div class="error-box">{error}</div>
  {:else if !locks}
    <p class="faint small"><span class="spinner"></span> Loading…</p>
  {:else if locks.length === 0}
    <p class="faint small">No locks. Nothing is using this repository.</p>
  {:else}
    <table class="data">
      <thead>
        <tr><th>Kind</th><th>Operation</th><th>Holder</th><th>Refreshed</th><th></th></tr>
      </thead>
      <tbody>
        {#each locks as l (l.id)}
          <tr>
            <td>
              <span class="badge {l.kind === 'exclusive' ? 'spark' : ''}">{l.kind}</span>
              {#if l.stale}<span class="badge danger">stale</span>{/if}
            </td>
            <td>{l.operation}</td>
            <td class="small">
              <span class="mono">{l.holder.host}</span>
              <span class="faint">pid {l.holder.pid} · v{l.holder.version}</span>
            </td>
            <td class="small" title="Created {fmtTime(l.created)}">{fmtRelative(l.lastModified)}</td
            >
            <td class="actions">
              <button
                class="btn sm danger"
                onclick={() => breakIt(l)}
                disabled={breaking === l.id}
                aria-label="Break lock {l.id}">Break</button
              >
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
  {#snippet actions()}
    <button class="btn" onclick={load}>Refresh</button>
    <button class="btn primary" onclick={() => (repository = null)}>Close</button>
  {/snippet}
</Modal>

<style>
  .small {
    font-size: var(--fs-sm);
    margin: 0;
  }
  .actions {
    text-align: right;
  }
</style>
