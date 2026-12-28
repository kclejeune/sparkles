<script lang="ts">
  // Promote a version to a mirror graph, or refresh a mirror that the resource already has.
  import { sourceLeases, sourceTarget } from '$lib/source-leases.svelte';
  import { untrack } from 'svelte';
  import { app } from '$lib/app.svelte';
  import { graphRestricted } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { startSourceTask } from '$lib/source-tasks.svelte';
  import { allowsVersion, graphProblem, sourceError } from '$lib/sources';
  import { promoteVersion, type Resource } from '$lib/sources-api';
  import Modal from '$components/Modal.svelte';

  const lease = sourceLeases();
  let {
    resource,
    version = '',
    target = null,
    onclose,
  }: {
    resource: Resource;
    version?: string;
    /** An existing mirror to refresh. Its dataset and graph cannot change. */
    target?: { dataset: string; graph: string; version: string } | null;
    onclose: () => void;
  } = $props();

  /** The versions that a promotion can name. */
  const versions = $derived(resource.versions.filter((v) => allowsVersion(resource, v, 'mirror')));
  let chosen = $state(untrack(() => version || versions.at(-1)?.version || ''));
  const valid = $derived(versions.some((v) => v.version === chosen));
  let dataset = $state(untrack(() => target?.dataset ?? ''));
  let stay = $state(untrack(() => app.datasetStay(dataset)));
  let graph = $state(untrack(() => target?.graph ?? ''));
  let busy = $state(false);
  let error = $state<string | null>(null);
  const datasets = $derived(
    app.datasets.filter((d) => auth.can(d.name, 'admin') && !graphRestricted(auth.who, d.name)),
  );
  const current = $derived(
    datasets.some((d) => d.name === dataset) && app.datasetStay(dataset) === stay,
  );
  $effect(() => {
    if (!target && dataset && !current) dataset = '';
  });

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    error = dataset ? graphProblem(graph) : 'Choose a dataset.';
    if (error) return;
    if (busy) return;
    const access = lease(
      () =>
        valid &&
        current &&
        auth.holder(dataset, 'admin') !== null &&
        sourceCatalog.permits([resource.id], 'mirror'),
    );
    if (!access) return;
    busy = true;
    try {
      const [id, v, to] = [resource.id, chosen, { dataset, graph }];
      await startSourceTask(
        [id],
        'mirror',
        (send) => promoteVersion(id, v, to, send),
        sourceTarget(to.dataset, 'admin'),
        access.beforeSend,
      );
      if (access.stands()) onclose();
    } catch (e) {
      if (!access.stands()) return;
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }
</script>

<Modal
  open
  title={target ? 'Promote to the mirror' : 'Create a mirror'}
  width={520}
  {onclose}
  closeDisabled={busy}
>
  <form inert={busy} id="mirror-source" onsubmit={submit}>
    <label class="field"
      >Version of {resource.id}
      <select class="select" bind:value={chosen} required>
        {#each versions as v (v.version)}
          <option value={v.version}
            >{v.version}{target?.version === v.version ? ' (in the mirror now)' : ''}</option
          >
        {/each}
      </select></label
    >
    {#if target}
      <p>
        The graph <span class="mono">{graph}</span> of <strong class="mono">{dataset}</strong> holds
        version {target.version}. The promotion replaces it in one commit.
      </p>
    {:else}
      <label class="field"
        >Dataset
        <select
          class="select"
          bind:value={dataset}
          onchange={(e) => (stay = app.datasetStay(e.currentTarget.value))}
          required
        >
          <option value="">Choose a dataset</option>
          {#each datasets as d (d.name)}<option value={d.name}>{d.name}</option>{/each}
        </select></label
      >
      <label class="field"
        >Graph <input
          class="input mono"
          bind:value={graph}
          required
          placeholder="https://example.org/graph"
        /></label
      >
      <p class="faint">
        The graph has to be empty. Afterwards only promotions write it, and it stays a mirror until
        the dataset is deleted. A dataset holds one mirror.
      </p>
    {/if}
  </form>
  {#if error}<div class="error-box" role="alert">{error}</div>{/if}
  {#snippet actions()}
    <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
    <button
      class="btn primary"
      form="mirror-source"
      disabled={busy || !valid || (!!dataset && !current)}
      >{target ? 'Promote' : 'Create mirror'}</button
    >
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
    overflow-wrap: anywhere;
  }
</style>
