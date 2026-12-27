<script lang="ts">
  // Install a vocabulary version with its pinned imports, one graph for each, and bind the
  // namespaces as prefixes of the dataset.
  import { onDestroy } from 'svelte';
  import { app } from '$lib/app.svelte';
  import { callerSessionKey } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { startSourceTask } from '$lib/source-tasks.svelte';
  import { lockResources, sourceError } from '$lib/sources';
  import { importLock, installBundle } from '$lib/sources-api';
  import Modal from '$components/Modal.svelte';

  let {
    id,
    version,
    resources,
    onclose,
  }: {
    id: string;
    version: string;
    /** Every resource that the bundle loads, or null while that is read again. */
    resources: string[] | null;
    onclose: () => void;
  } = $props();
  let dataset = $state('');
  let busy = $state(false);
  let error = $state<string | null>(null);
  const datasets = $derived(app.datasets.filter((d) => auth.can(d.name, 'write')));
  /** Whether the server confirmed the access. While the caller is read again, it did not. */
  const may = (ds: string) => !auth.rechecking && auth.confirmed(ds, 'write');
  const writable = $derived(!!dataset && may(dataset));
  // A choice that the list no longer has would still be sent, though the menu shows none.
  $effect(() => {
    if (dataset && !datasets.some((d) => d.name === dataset)) dataset = '';
  });

  let open = true;
  onDestroy(() => (open = false));

  /** Refuses to install in `ds` once the dataset is gone, even if another takes its name. */
  function watchDataset(ds: string, wanted: () => boolean) {
    const listed = () => app.datasets.some((d) => d.name === ds);
    let gone = false;
    const end = $effect.root(() => {
      $effect(() => {
        if (!listed()) gone = true;
      });
    });
    const check = () => {
      if (gone || !listed() || !may(ds) || !wanted())
        throw new Error('Your access to the dataset changed, so nothing was sent.');
    };
    return { check, end };
  }

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !resources || !writable) return;
    busy = true;
    error = null;
    const [r, v, ds, caller] = [id, version, dataset, callerSessionKey(auth.who)];
    // A late answer must not close the dialog of the next caller, or another dialog.
    const current = () => open && callerSessionKey(auth.who) === caller;
    // The first attempt ends with the dialog. A retry starts from the task, after it closed.
    let first = true;
    const watch = () => {
      const initial = first;
      first = false;
      return watchDataset(ds, () => !initial || open);
    };
    try {
      // The server loads every pinned import too, so each of them needs the grant. A version
      // can be removed and added again with other imports, so each start reads them anew.
      const wanted = async () => lockResources(await importLock(r, v));
      await startSourceTask(
        wanted,
        'load',
        (beforeSend) => installBundle(r, v, ds, beforeSend),
        watch,
      );
      if (current()) onclose();
    } catch (e) {
      if (current()) error = sourceError(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal open title="Install {id} {version}" {onclose} closeDisabled={busy}>
  <form id="install-bundle" onsubmit={submit}>
    <label class="field"
      >Dataset
      <select class="select" bind:value={dataset} required>
        <option value="">Choose a dataset</option>
        {#each datasets as d (d.name)}<option value={d.name}>{d.name}</option>{/each}
      </select></label
    >
  </form>
  <p>
    The vocabulary and each vocabulary it imports replace one graph of their own in the dataset, in
    one commit with their prefixes.
  </p>
  {#if error}<div class="error-box" role="alert">{error}</div>{/if}
  {#snippet actions()}
    <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
    <button class="btn primary" form="install-bundle" disabled={busy || !writable || !resources}
      >Install</button
    >
  {/snippet}
</Modal>

<style>
  p {
    margin: 0;
  }
</style>
