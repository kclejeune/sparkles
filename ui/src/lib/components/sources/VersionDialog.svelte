<script lang="ts">
  import { sourceLeases } from '$lib/source-leases.svelte';
  import { untrack } from 'svelte';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import {
    currentVersion,
    emptyVersion,
    sourceError,
    versionDraft,
    versionInput,
    versionProblem,
  } from '$lib/sources';
  import { addVersion, type Resource } from '$lib/sources-api';
  import Modal from '$components/Modal.svelte';
  import VersionFields from './VersionFields.svelte';

  const lease = sourceLeases();
  let { resource, onclose }: { resource: Resource; onclose: () => void } = $props();
  // The current version's files are a start for the next one. Its digests are not, since a
  // digest pins the bytes of one release.
  let draft = $state(
    untrack(() => {
      const now = currentVersion(resource);
      if (!now) return emptyVersion();
      const next = versionDraft({ distributions: now.distributions });
      for (const d of next.distributions) d.sha256 = d.byteSize = '';
      return next;
    }),
  );
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    error = versionProblem(draft, sourceCatalog.admin);
    if (error) return;
    if (busy) return;
    const access = lease(() => sourceCatalog.permits([resource.id], 'add-version'));
    if (!access) return;
    busy = true;
    try {
      await addVersion(resource.id, versionInput(draft), access.beforeSend);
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

<Modal open title="Add a version of {resource.id}" width={600} {onclose} closeDisabled={busy}>
  <form id="add-version" onsubmit={submit}>
    <VersionFields bind:draft admin={sourceCatalog.admin} />
    <p class="faint">A version cannot change once it is added. A correction is a new version.</p>
  </form>
  {#if error}<div class="error-box" role="alert">{error}</div>{/if}
  {#snippet actions()}
    <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
    <button class="btn primary" form="add-version" disabled={busy}>Add version</button>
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
