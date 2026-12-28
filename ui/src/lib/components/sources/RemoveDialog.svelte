<script lang="ts">
  // Retire or remove a version, or delete a resource, after showing what depends on it.
  import { sourceLeases } from '$lib/source-leases.svelte';
  import { onMount } from 'svelte';
  import { routes } from '$lib/routes';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { pinnedBy, sourceError } from '$lib/sources';
  import { deleteResource, removeVersion, retireVersion, type Resource } from '$lib/sources-api';
  import ConfirmDangerModal from '$components/ConfirmDangerModal.svelte';

  export type Removal = { action: 'retire' | 'remove-version' | 'delete'; version?: string };

  const lease = sourceLeases();
  let {
    resource,
    removal,
    onclose,
    ondone,
  }: {
    resource: Resource;
    removal: Removal;
    onclose: () => void;
    ondone: () => void;
  } = $props();

  const usage = $derived(sourceCatalog.usage(resource.id));
  onMount(() => sourceCatalog.readUsage([resource.id], true));
  /** Each graph once, though several files of a version can be loaded into it. */
  const graphs = $derived([
    ...new Map(
      (usage.data?.bindings ?? [])
        .filter((b) => !removal.version || b.version === removal.version)
        .map((b) => [JSON.stringify([b.dataset, b.graph, b.mirror]), b] as const),
    ),
  ]);
  const pins = $derived(
    (removal.version ? [removal.version] : resource.versions.map((v) => v.version)).flatMap((v) =>
      pinnedBy(sourceCatalog.resources, resource.id, v),
    ),
  );
  let busy = $state(false);
  let error = $state<string | null>(null);

  const text = $derived(
    removal.action === 'retire'
      ? { title: `Retire ${resource.id} ${removal.version}?`, confirm: 'Retire version' }
      : removal.action === 'remove-version'
        ? { title: `Remove ${resource.id} ${removal.version}?`, confirm: 'Remove version' }
        : { title: `Delete ${resource.id}?`, confirm: 'Delete resource' },
  );

  async function confirm() {
    if (busy) return;
    const access = lease(() => sourceCatalog.permits([resource.id], removal.action));
    if (!access) return;
    busy = true;
    error = null;
    try {
      if (removal.action === 'delete') await deleteResource(resource.id, access.beforeSend);
      else if (removal.action === 'retire')
        await retireVersion(resource.id, removal.version!, access.beforeSend);
      else await removeVersion(resource.id, removal.version!, access.beforeSend);
      if (!access.stands()) return;
      ondone();
      await sourceCatalog.changed();
    } catch (e) {
      if (!access.stands()) return;
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }
</script>

<ConfirmDangerModal
  open
  title={text.title}
  confirmLabel={text.confirm}
  {busy}
  {error}
  {onclose}
  onconfirm={confirm}
>
  {#if removal.action === 'retire'}
    <p>
      New loads, fetches and promotions of this version are refused. Its record, digests and
      provenance stay, and graphs that were loaded from it keep their data. Retiring cannot be
      undone.
    </p>
  {:else if removal.action === 'remove-version'}
    <p>
      The version and its digests leave the catalog. The graphs that were loaded from it keep their
      data and their load manifests. Retire the version to keep its record.
    </p>
  {:else}
    <p>The resource, its versions and its check schedule leave the catalog. No graph changes.</p>
  {/if}
  <h3>Affected consumers</h3>
  {#if usage.data}
    {#if graphs.length || pins.length}
      <ul data-testid="consumers">
        {#each graphs as [key, b] (key)}
          <li>
            <a class="mono" href={routes.dataset(b.dataset, { tab: 'sources' })}>{b.dataset}</a>,
            graph <span class="mono">{b.graph}</span>
            {#if b.mirror}<span class="badge info">mirror</span>{/if}
          </li>
        {/each}
        {#each pins as p (`${p.resource} ${p.version}`)}
          <li>
            Catalog record
            <a class="mono" href={routes.sourceVersion(p.resource, p.version)}
              >{p.resource} {p.version}</a
            >
          </li>
        {/each}
      </ul>
    {:else}
      <p>No graph or catalog record that you can see uses it.</p>
    {/if}
    {#if !usage.data.complete}
      <p class="faint">
        The provenance of some datasets is partly unknown, so this list may be incomplete.
      </p>
    {/if}
  {:else if usage.error}
    <p class="bad">Could not read what uses it. {sourceError(usage.error)}</p>
  {:else}
    <p role="status"><span class="spinner"></span> Reading what uses it…</p>
  {/if}
</ConfirmDangerModal>

<style>
  p,
  h3 {
    margin: 0;
  }
  h3 {
    font-size: var(--fs);
  }
  ul {
    max-height: 14rem;
    overflow: auto;
    margin: 0;
    padding-left: var(--sp-5);
  }
  li {
    overflow-wrap: anywhere;
  }
  .bad {
    color: var(--danger);
  }
</style>
