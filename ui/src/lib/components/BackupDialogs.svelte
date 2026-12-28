<script lang="ts">
  // The dialogs of a backup row: details drawer, restore, verify and delete (typed
  // confirmation). Pages call `show(kind, backup)` (bind:this) and get `onchanged`.
  import { onDestroy } from 'svelte';
  import * as api from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth, endWithCaller } from '$lib/auth.svelte';
  import * as b from '$lib/backups';
  import { LatestRun } from '$lib/supersede';
  import BackupDrawer from './BackupDrawer.svelte';
  import Modal from './Modal.svelte';
  import RestoreDialog from './RestoreDialog.svelte';
  import VerifyDialog from './VerifyDialog.svelte';

  let {
    backups = [],
    readonlyRepos = [],
    readOnly = false,
    onchanged,
  }: {
    /** The backups listed next to the dialogs (restore offers the same dataset's). */
    backups?: b.BackupSummary[];
    /** Repositories that refuse deletes. */
    readonlyRepos?: string[];
    /** The server is read-only. */
    readOnly?: boolean;
    onchanged?: () => void;
  } = $props();

  let drawer = $state<b.BackupSummary | null>(null);
  let restore = $state<b.BackupSummary | null>(null);
  let verify = $state<b.VerifyTarget | null>(null);
  let del = $state<b.BackupSummary | null>(null);
  let confirmText = $state('');
  let deleting = $state(false);
  let error = $state<string | null>(null);

  /** Opens the details drawer or one of the dialogs for a backup. */
  export function show(kind: 'details' | 'restore' | 'verify' | 'delete', bk: b.BackupSummary) {
    if (kind === 'details') drawer = bk;
    else if (kind === 'restore') restore = bk;
    else if (kind === 'verify') verify = { kind: 'backup', backup: bk };
    else {
      runs.abortAll();
      del = bk;
      confirmText = '';
      deleting = false;
      error = null;
    }
  }

  const canAdmin = (bk: b.BackupSummary | null) =>
    !!bk && auth.holder(bk.dataset.name, 'admin') !== null;
  const canDelete = (bk: b.BackupSummary | null) =>
    canAdmin(bk) && !!bk && !readonlyRepos.includes(bk.repository);

  const siblings = $derived(
    restore
      ? backups.filter(
          (x) => x.dataset.id === restore?.dataset.id || x.dataset.name === restore?.dataset.name,
        )
      : [],
  );

  /** The delete of the open dialog. One of an earlier dialog leaves this one alone. */
  const runs = new LatestRun();
  let destroyed = false;
  onDestroy(() => {
    destroyed = true;
    runs.abortAll();
  });
  endWithCaller({
    open: () => del != null,
    access: () => ({ ds: del?.dataset.name ?? '', need: 'admin' }),
    end: () => (del = null),
    revoke: () => (confirmText = ''),
  });

  async function remove() {
    if (!del || deleting || !canDelete(del) || confirmText !== del.name) return;
    const target = del;
    const owns = runs.claim('delete');
    const lease = auth.lease(target.dataset.name, 'admin', () => owns() && del === target);
    if (!lease) return;
    deleting = true;
    error = null;
    try {
      await b.deleteBackup(...b.pathOf(target), lease.beforeSend);
      if (lease.mine())
        toasts.push(
          'success',
          `Deleted ${target.name}`,
          'Its blobs are removed by the next garbage collection.',
        );
      if (owns()) del = null;
      if (!destroyed) onchanged?.();
    } catch (e) {
      if (owns()) error = api.errorMessage(e);
    } finally {
      if (owns()) deleting = false;
    }
  }
</script>

<BackupDrawer
  bind:backup={drawer}
  canAdmin={canAdmin(drawer)}
  canDelete={canDelete(drawer)}
  onaction={show}
/>
<RestoreDialog
  bind:backup={restore}
  choices={siblings}
  {readOnly}
  onfinished={() => onchanged?.()}
/>
<VerifyDialog bind:target={verify} onfinished={() => onchanged?.()} />

<Modal
  closeDisabled={deleting}
  open={del != null}
  title="Delete backup?"
  onclose={() => (del = null)}
>
  {#if del}
    <p>
      This deletes the manifest of <strong class="mono">{del.name}</strong> (commit {del.commit.seq} of
      {del.dataset.name}) from <span class="mono">{del.repository}</span>. Other backups are not
      affected. Blobs used only by this backup are removed by the next garbage collection.
    </p>
    <label class="field">
      Type the backup name to confirm
      <input
        class="input mono"
        bind:value={confirmText}
        placeholder={del.name}
        autocomplete="off"
        spellcheck="false"
      />
    </label>
    {#if error}<div class="error-box">{error}</div>{/if}
  {/if}
  {#snippet actions()}
    <button class="btn" disabled={deleting} onclick={() => (del = null)}>Cancel</button>
    <button
      class="btn danger solid"
      onclick={remove}
      disabled={deleting || !canDelete(del) || confirmText !== del?.name}
    >
      {#if deleting}<span class="spinner"></span>{/if} Delete backup
    </button>
  {/snippet}
</Modal>
