<script lang="ts">
  // Install a vocabulary version with its pinned imports, one graph for each, and bind the
  // namespaces as prefixes of the dataset.
  import { app } from '$lib/app.svelte';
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

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!resources) return;
    busy = true;
    error = null;
    try {
      const [r, v, ds] = [id, version, dataset];
      // The server loads every pinned import too, so each of them needs the grant. A version
      // can be removed and added again with other imports, so each start reads them anew.
      const wanted = async () => lockResources(await importLock(r, v));
      await startSourceTask(wanted, 'load', () => installBundle(r, v, ds));
      onclose();
    } catch (e) {
      error = sourceError(e);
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
    <button class="btn primary" form="install-bundle" disabled={busy || !dataset || !resources}
      >Install</button
    >
  {/snippet}
</Modal>

<style>
  p {
    margin: 0;
  }
</style>
