<script lang="ts">
  // The role changes of one dataset, each behind a dialog. The page mounts one instance per
  // dataset, so a dialog never carries over to another. A promotion, a demotion and a reseed
  // ask for the dataset's name as well.
  import { onDestroy } from 'svelte';
  import { toasts } from '$lib/app.svelte';
  import { fmtInt } from '$lib/format';
  import {
    actionFailure,
    availableActions,
    lagText,
    MAX_CATCH_UP_SECONDS,
    promotionRisk,
    replicationIdentity,
    runReplicationAction,
    type ReplicationAction,
    type ReplicationStatus,
  } from '$lib/replication';
  import ConfirmDangerModal from './ConfirmDangerModal.svelte';

  let {
    ds,
    status,
    current,
    onchanged,
  }: {
    ds: string;
    status: ReplicationStatus;
    /** Whether `status` is the current state. A role change is not offered on an old one. */
    current: boolean;
    /** The server's state changed, or may have. */
    onchanged: () => void;
  } = $props();

  const TEXT: Record<ReplicationAction, { button: string; title: string; done: string }> = {
    promote: { button: 'Promote…', title: 'Promote to primary?', done: 'is now a primary' },
    demote: { button: 'Demote…', title: 'Demote this primary?', done: 'now refuses writes' },
    pause: { button: 'Pause…', title: 'Pause replication?', done: 'paused replication' },
    resume: { button: 'Resume…', title: 'Resume replication?', done: 'resumed replication' },
    reseed: { button: 'Reseed…', title: 'Reseed this replica?', done: 'was reseeded' },
  };
  const NAMED: ReplicationAction[] = ['promote', 'demote', 'reseed'];

  let open = $state<ReplicationAction | null>(null);
  let typed = $state('');
  let catchUp = $state<number | null>(0);
  let busy = $state(false);
  let error = $state<string | null>(null);
  // what the open dialog was about: consent to change one copy and its primary is not consent
  // to change another, even if the first comes back
  let asked = $state<string | null>(null);
  let moved = $state(false);
  let gone = false;
  onDestroy(() => (gone = true));

  const identity = $derived(replicationIdentity(status));
  $effect(() => {
    // also while an action runs: if it fails, the name typed for the old identity is void
    if (open === null || identity === asked) return;
    moved = true;
    typed = '';
  });

  const actions = $derived(availableActions(status));
  const catchUpOk = $derived(
    Number.isInteger(catchUp) && catchUp! >= 0 && catchUp! <= MAX_CATCH_UP_SECONDS,
  );
  // the state may move on under an open dialog
  const blocked = $derived(
    open === null
      ? null
      : !current
        ? 'The replication status is not current. Wait for a fresh read.'
        : !actions.includes(open)
          ? 'The dataset’s replication state changed, and this action no longer applies.'
          : moved || identity !== asked
            ? 'The dataset’s ID or its primary changed after this dialog opened. Cancel, and start again.'
            : null,
  );
  const incomplete = $derived(
    open === null ||
      (NAMED.includes(open) && typed !== ds) ||
      (open === 'promote' && !catchUpOk) ||
      blocked !== null,
  );

  function ask(a: ReplicationAction) {
    open = a;
    asked = identity;
    moved = false;
    typed = '';
    catchUp = 0;
    error = null;
  }

  async function run() {
    const action = open;
    if (!action || busy || incomplete) return;
    busy = true;
    error = null;
    try {
      await runReplicationAction(ds, action, catchUp ?? 0);
      toasts.push('success', `${ds} ${TEXT[action].done}`);
      open = null;
      onchanged();
    } catch (e) {
      const f = actionFailure(e);
      error = f.uncertain
        ? `The server did not confirm the change, which may have taken effect. Check the role before trying again. ${f.message}`
        : f.message;
      // the dialog left with its dataset, so the failure shows beside the new one
      if (gone) toasts.push('error', `${ds}: ${TEXT[action].title} failed`, error);
      onchanged();
    } finally {
      busy = false;
    }
  }
</script>

{#if actions.length}
  <div class="actions" role="group" aria-label="Replication actions">
    {#each actions as a (a)}
      <button
        class="btn"
        class:danger={NAMED.includes(a)}
        disabled={!current || busy}
        onclick={() => ask(a)}>{TEXT[a].button}</button
      >
    {/each}
    {#if !current}<span class="faint">Actions need a current status.</span>{/if}
  </div>
{:else}
  <p class="faint">No action on this page applies to the dataset’s state.</p>
{/if}

<ConfirmDangerModal
  open={open !== null}
  title={open ? TEXT[open].title : ''}
  confirmLabel={open ? TEXT[open].button.replace('…', '') : ''}
  {busy}
  disabled={incomplete}
  {error}
  onclose={() => (open = null)}
  onconfirm={run}
>
  {#if open === 'promote'}
    <p>
      <strong class="mono">{ds}</strong> stops following
      <span class="mono">{status.primary?.url ?? 'its primary'}</span>, gets a new dataset ID and
      takes writes. The old primary keeps taking writes too until it is stopped or demoted, so stop
      its writes first.
    </p>
    <p>
      <strong>{promotionRisk(status)}</strong>
      <span class="muted">
        Applied here: commit {fmtInt(status.applied)}. Primary’s last known head: {status.primaryHead ==
        null
          ? 'unknown'
          : `commit ${fmtInt(status.primaryHead)}`}. Lag: {lagText(status)}.
      </span>
    </p>
    <label class="field">
      Seconds to wait for missing commits, 0 to {MAX_CATCH_UP_SECONDS}
      <input
        class="input"
        type="number"
        min="0"
        max={MAX_CATCH_UP_SECONDS}
        step="1"
        aria-invalid={!catchUpOk}
        bind:value={catchUp}
        disabled={busy}
      />
    </label>
    <p class="faint">The promotion goes ahead when the wait ends, even with commits missing.</p>
  {:else if open === 'demote'}
    <p>
      <strong class="mono">{ds}</strong> refuses every write from now on. This page cannot undo it. The
      dataset takes writes again only after it follows another primary and is promoted.
    </p>
  {:else if open === 'reseed'}
    <p>
      The server downloads a full copy of <strong class="mono">{ds}</strong> from
      <span class="mono">{status.primary?.url ?? 'its primary'}</span> and replaces the local data with
      it. Requests fail while it swaps the two. The replaced directory stays on disk until an operator
      removes it.
    </p>
  {:else if open === 'pause'}
    <p>
      <strong class="mono">{ds}</strong> stops applying the primary’s commits and falls behind until it
      resumes. Its readiness check fails while it is paused.
    </p>
  {:else if open === 'resume'}
    <p><strong class="mono">{ds}</strong> applies the primary’s commits again.</p>
  {/if}
  {#if open && NAMED.includes(open)}
    <label class="field">
      Type the dataset name to confirm
      <input
        class="input mono"
        bind:value={typed}
        placeholder={ds}
        autocomplete="off"
        disabled={busy}
      />
    </label>
  {/if}
  {#if blocked && !busy}<p class="muted" role="status">{blocked}</p>{/if}
</ConfirmDangerModal>

<style>
  .actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  p {
    margin: 0;
  }
</style>
