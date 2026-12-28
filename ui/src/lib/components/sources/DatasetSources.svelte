<script lang="ts">
  // The Sources tab of a dataset: the graphs that were loaded from catalog resources, what
  // their files cost, and the manifest of each load. The contract reports usage by resource,
  // so the tab reads the usage of every resource the caller sees.
  import { sourceLeases, sourceTarget } from '$lib/source-leases.svelte';
  import { onMount, untrack } from 'svelte';
  import type { PrefixMap } from '$lib/rdf';
  import { app } from '$lib/app.svelte';
  import { graphRestricted } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import { fmtBytes, fmtInt } from '$lib/format';
  import { DatasetRead } from '$lib/read-state.svelte';
  import { routes } from '$lib/routes';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { followSourceTasks, startSourceTask, taskConcerns } from '$lib/source-tasks.svelte';
  import { allows, findVersion, graphsOf, sourceError, storageFigures } from '$lib/sources';
  import { readManifest, reloadManifest, type SourceProvenance } from '$lib/sources-api';
  import type { WithdrawalTarget } from '$lib/source-withdrawal';
  import ConfirmDangerModal from '$components/ConfirmDangerModal.svelte';
  import ReadNotice from '$components/ReadNotice.svelte';
  import SourceWithdrawalExplorer from '$components/SourceWithdrawalExplorer.svelte';
  import LoadDialog from './LoadDialog.svelte';
  import SourceFigures from './SourceFigures.svelte';
  import SourceTaskPanel from './SourceTaskPanel.svelte';

  const lease = sourceLeases();
  let {
    ds,
    prefixes = {},
    onchanged,
  }: { ds: string; prefixes?: PrefixMap; onchanged?: () => void } = $props();

  onMount(() => followSourceTasks());
  const ids = $derived(sourceCatalog.resources.map((r) => r.id));
  $effect(() => sourceCatalog.readUsage(ids));

  const reads = $derived(ids.map((id) => sourceCatalog.usage(id)));
  const usages = $derived(sourceCatalog.usages(ids));
  const settled = $derived(reads.filter((r) => r.data !== null || r.error !== null).length);
  const failed = $derived(reads.filter((r) => r.data === null && r.error !== null).length);
  const incomplete = $derived(failed > 0 || usages.some((u) => !u.complete));
  const graphs = $derived(graphsOf(usages, ds));
  const figures = $derived(storageFigures(usages, (b) => b.dataset === ds));

  const mayLoad = $derived(
    auth.can(ds, 'write') && sourceCatalog.resources.some((r) => allows(r, 'load')),
  );
  let loading = $state(false);
  let withdrawal = $state.raw<WithdrawalTarget | null>(null);

  // --- the manifest of one load -----------------------------------------------------------
  let commit = $state<number | null>(null);
  let manifestStay = $state<number | null>(null);
  const manifest = new DatasetRead<SourceProvenance>(
    (key, signal) => readManifest(ds, Number(key), { signal }),
    Number.POSITIVE_INFINITY,
  );
  onMount(() => () => manifest.stop());
  const stay = $derived.by(() => {
    void app.datasets;
    return app.datasetStay(ds);
  });
  // A manifest can arrive before dataset discovery. Read it again under
  // the confirmed identity, but never follow a known dataset to a replacement.
  // A grant change also requires a fresh read since it can hide files.
  $effect(() => {
    void sourceCatalog.grants;
    const current = stay;
    untrack(() => {
      const read = manifest.ds;
      if (read === null) return;
      manifest.clear();
      if (manifestStay !== null && manifestStay !== current) {
        manifestStay = null;
        return;
      }
      manifestStay = current;
      void manifest.load(read);
    });
  });
  function show(n: number | null) {
    if (n == null || !Number.isSafeInteger(n) || n < 1) return;
    manifestStay = app.datasetStay(ds);
    commit = n;
    void manifest.load(String(n));
  }
  const shown = $derived(manifest.data);
  /** A reload needs a grant on every source of the manifest. */
  const mayReload = $derived(
    !!shown &&
      manifestStay !== null &&
      manifestStay === stay &&
      !graphRestricted(auth.who, ds) &&
      auth.can(ds, 'write') &&
      shown.plan.files.every((f) => allows(sourceCatalog.find(f.source.resource), 'load')),
  );
  /**
   * Whether the caller may withdraw `t` here. The tab belongs to the catalog, so it takes a
   * grant to load every known source of what is withdrawn beside write access to the dataset.
   * A source or a claim can reach any graph, so it takes the grant on all of them. A source
   * whose usage is not known yet could also be one of the graph's, so nothing is allowed
   * before the provenance is complete.
   */
  const provenance = $derived(sourceCatalog.knows(ids));
  function mayWithdraw(t: WithdrawalTarget): boolean {
    if (!provenance) return false;
    const known = [
      ...graphs.map((g) => [g.graph, g.resource] as const),
      ...(shown?.plan.files ?? []).map((f) => [f.graph, f.source.resource] as const),
    ];
    const ids = known.flatMap(([g, id]) => (t.kind !== 'graph' || g === t.iri ? [id] : []));
    return auth.can(ds, 'write') && sourceCatalog.permits(ids, 'load');
  }

  let asking = $state(false);
  $effect(() => {
    if (!mayLoad) loading = false;
    if (!mayReload) asking = false;
  });
  let busy = $state(false);
  let error = $state<string | null>(null);
  async function reload() {
    if (busy || !asking || !shown || manifest.ds == null) return;
    const [name, n] = [ds, Number(manifest.ds)];
    const access = lease(
      () =>
        manifestStay !== null &&
        manifestStay === app.datasetStay(ds) &&
        asking &&
        mayReload &&
        ds === name &&
        Number(manifest.ds) === n,
    );
    if (!access) return;
    busy = true;
    error = null;
    try {
      const resources = [...new Set(shown.plan.files.map((f) => f.source.resource))];
      await startSourceTask(
        resources,
        'load',
        (send) => reloadManifest(name, n, send),
        sourceTarget(name, 'reload'),
        access.beforeSend,
      );
      if (access.stands()) asking = false;
    } catch (e) {
      if (access.stands()) error = sourceError(e);
    } finally {
      busy = false;
    }
  }
</script>

{#snippet sourceLink(resource: string, version: string)}
  {@const r = sourceCatalog.find(resource)}
  {#if r && findVersion(r, version)}
    <a class="mono" href={routes.sourceVersion(resource, version)}>{resource} {version}</a>
  {:else}
    <span class="mono">{resource} {version}</span>
  {/if}
{/snippet}

<div class="stack">
  <SourceTaskPanel
    quiet
    filter={(t) =>
      t.dataset === ds ||
      (t.dataset === '' &&
        ids.some((id) => taskConcerns(t, id) && graphs.some((g) => g.resource === id)))}
  />

  <section class="panel" aria-labelledby="dataset-sources-title">
    <div class="panel-head">
      <h2 id="dataset-sources-title">Graphs from sources</h2>
      <span class="count-badge">{fmtInt(graphs.length)}</span>
      <span class="spacer"></span>
      {#if mayLoad}
        <button class="btn sm primary" onclick={() => (loading = true)}>Load a source</button>
      {/if}
    </div>
    <div class="panel-body stack">
      <SourceFigures {figures} label="Storage of the sources of {ds}" />
      {#if settled < ids.length}
        <p role="status" class="faint">
          <span class="spinner"></span> Reading the usage of {fmtInt(ids.length)} catalog resources…
        </p>
      {:else if incomplete}
        <p class="warn">
          Some provenance could not be read, so graphs may be missing from this list.
        </p>
      {/if}
    </div>
    {#if graphs.length}
      <div class="table-scroll">
        <table class="data">
          <thead>
            <tr>
              <th>Graph</th><th>Source version</th><th class="num">Logical bytes</th>
              <th>Loaded in</th><th></th>
            </tr>
          </thead>
          <tbody>
            {#each graphs as g, i (i)}
              <tr>
                <td class="mono wrap"
                  >{g.graph}
                  {#if g.mirror}<span class="badge info">mirror</span>{/if}</td
                >
                <td>{@render sourceLink(g.resource, g.version)}</td>
                <td class="num">{g.logicalBytes == null ? 'Unknown' : fmtBytes(g.logicalBytes)}</td>
                <td
                  ><button class="btn sm" onclick={() => show(g.commit)}>Commit {g.commit}</button
                  ></td
                >
                <td class="actions">
                  <div class="cell-actions">
                    {#if !g.mirror}
                      <button
                        class="btn sm"
                        aria-label={`Preview withdrawal of ${g.graph}`}
                        onclick={() => (withdrawal = { kind: 'graph', iri: g.graph })}
                        >Preview withdrawal</button
                      >
                    {/if}
                  </div>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if settled === ids.length}
      <p class="panel-body faint">No graph of this dataset was loaded from a source you can see.</p>
    {/if}
  </section>

  <section class="panel" aria-labelledby="provenance-title">
    <div class="panel-head"><h2 id="provenance-title">Load provenance</h2></div>
    <div class="panel-body stack">
      <form
        class="row"
        onsubmit={(e) => {
          e.preventDefault();
          show(commit);
        }}
      >
        <label class="form-row"
          >Commit <input class="input" type="number" min="1" step="1" bind:value={commit} /></label
        >
        <button class="btn" disabled={!commit || manifest.loading}>Read manifest</button>
      </form>
      {#if manifest.ds !== null}
        <ReadNotice
          phase={manifest.phase(0)}
          what="the manifest"
          error={manifest.error}
          at={manifest.at}
          busy={manifest.loading}
          unsupported="Commit {manifest.ds} has no source manifest that you can read."
          onretry={() => show(Number(manifest.ds))}
        />
      {/if}
      {#if shown}
        <p>
          Commit {manifest.ds}{#if shown.by}, loaded by <span class="mono">{shown.by}</span
            >{/if}{#if shown.reloadedFrom != null}, reloaded from commit {shown.reloadedFrom}{/if}.
        </p>
      {/if}
    </div>
    {#if shown}
      <div class="table-scroll">
        <table class="data">
          <thead>
            <tr><th>Graph</th><th>Source version</th><th>File</th><th></th></tr>
          </thead>
          <tbody>
            {#each shown.plan.files as f, i (i)}
              <tr>
                <td class="mono wrap">{f.graph}</td>
                <td>{@render sourceLink(f.source.resource, f.source.version)}</td>
                <td class="mono wrap">{f.url ?? f.sha256}</td>
                <td class="actions">
                  <div class="cell-actions">
                    <button
                      class="btn sm"
                      aria-label={`Preview withdrawal of ${f.graph}`}
                      onclick={() => (withdrawal = { kind: 'graph', iri: f.graph })}
                      >Preview withdrawal</button
                    >
                  </div>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if mayReload}
        <p class="panel-body">
          <button class="btn" onclick={() => ((error = null), (asking = true))}
            >Reload graphs…</button
          >
        </p>
      {/if}
    {/if}
  </section>
</div>

{#if loading && mayLoad}<LoadDialog dataset={ds} onclose={() => (loading = false)} />{/if}
<ConfirmDangerModal
  open={asking && mayReload}
  title="Reload from commit {manifest.ds}?"
  confirmLabel="Reload graphs"
  {busy}
  {error}
  onclose={() => (asking = false)}
  onconfirm={reload}
>
  <p>
    The files of the manifest replace the current content of their graphs in
    <strong class="mono">{ds}</strong>, in one new commit.
  </p>
</ConfirmDangerModal>
{#if withdrawal}
  <SourceWithdrawalExplorer
    {ds}
    target={withdrawal}
    {prefixes}
    canWrite={mayWithdraw}
    needs={provenance || !auth.can(ds, 'write')
      ? 'write access to this dataset and to its sources in the catalog'
      : 'the complete provenance of this dataset, which has not been read'}
    suggestions={{
      graph: [
        ...new Set([
          ...graphs.map((g) => g.graph),
          ...(shown?.plan.files ?? []).map((f) => f.graph),
        ]),
      ],
    }}
    onapplied={() => {
      void sourceCatalog.changed();
      onchanged?.();
    }}
    onclose={() => (withdrawal = null)}
  />
{/if}

<style>
  .stack {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--gap);
  }
  .panel-body.stack {
    gap: var(--sp-3);
  }
  p {
    margin: 0;
  }
  form {
    flex-wrap: wrap;
  }
  .wrap {
    overflow-wrap: anywhere;
    min-width: 12rem;
  }
  .warn {
    color: var(--warn);
  }
</style>
