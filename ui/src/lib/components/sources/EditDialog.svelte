<script lang="ts">
  // Edit the description of a resource. The dialog reads the record and its entity tag when it
  // opens, so a change by someone else in the meantime is refused and not overwritten.
  import { sourceLeases } from '$lib/source-leases.svelte';
  import { onMount } from 'svelte';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { resourceDraft, resourceUpdate, sourceError } from '$lib/sources';
  import * as api from '$lib/sources-api';
  import Modal from '$components/Modal.svelte';
  import ResourceFields from './ResourceFields.svelte';

  const lease = sourceLeases();
  let { id, onclose }: { id: string; onclose: () => void } = $props();
  let read = $state.raw<{ resource: api.Resource; etag: string } | null>(null);
  let draft = $state(resourceDraft());
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function load() {
    if (busy) return;
    const access = lease(() => sourceCatalog.permits([id], 'edit'));
    if (!access) return;
    busy = true;
    error = null;
    try {
      const next = await api.readResource(id);
      if (!access.stands()) return;
      draft = resourceDraft(next.resource);
      read = next;
    } catch (e) {
      if (!access.stands()) return;
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }
  onMount(() => void load());

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!read || read.resource.id !== id) return;
    if (busy) return;
    const access = lease(() => sourceCatalog.permits([id], 'edit'));
    if (!access) return;
    busy = true;
    error = null;
    try {
      await api.updateResource(
        id,
        resourceUpdate(read.resource, draft),
        read.etag,
        access.beforeSend,
      );
      if (!access.stands()) return;
      await sourceCatalog.changed();
      if (access.stands()) onclose();
    } catch (e) {
      if (!access.stands()) return;
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal open title="Edit {id}" width={560} {onclose} closeDisabled={busy}>
  {#if read}
    <form id="edit-source" onsubmit={submit}><ResourceFields bind:draft /></form>
    <p class="faint">
      A change of the licence withdraws the recorded acceptance of restricted terms.
    </p>
  {:else if !error}
    <p role="status"><span class="spinner"></span> Loading the record…</p>
  {/if}
  {#if error}
    <div class="error-box" role="alert">
      {error}
      <button class="btn sm" onclick={load} disabled={busy}>Load the current record</button>
    </div>
  {/if}
  {#snippet actions()}
    <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
    <button class="btn primary" form="edit-source" disabled={busy || !read}>Save</button>
  {/snippet}
</Modal>

<style>
  form {
    display: grid;
    gap: var(--sp-3);
  }
  p {
    margin: 0;
    font-size: var(--fs-sm);
  }
</style>
