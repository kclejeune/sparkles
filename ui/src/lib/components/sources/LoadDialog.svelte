<script lang="ts">
  // Load source versions into named graphs of a dataset. The first step chooses versions,
  // graphs and a dataset. The second shows the resolved files and what each graph holds now,
  // and a replacement has to be confirmed against that head, which `If-Match` then names.
  import { untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { fmtBytes, fmtCount } from '$lib/format';
  import { revisionTag } from '$lib/reviewed-revision';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { startSourceTask } from '$lib/source-tasks.svelte';
  import {
    allows,
    currentVersion,
    findVersion,
    graphProblem,
    loadRecipeOf,
    sourceError,
    type LoadInput,
  } from '$lib/sources';
  import { loadRecipe, planLoad, type SourceLoadPlan, type SourceRecipe } from '$lib/sources-api';
  import Modal from '$components/Modal.svelte';

  let {
    resource = '',
    version = '',
    dataset = '',
    onclose,
  }: { resource?: string; version?: string; dataset?: string; onclose: () => void } = $props();

  const first = (id: string, v = ''): LoadInput => {
    const r = sourceCatalog.find(id);
    return {
      resource: id,
      version: v || (r && currentVersion(r)?.version) || '',
      graph: '',
      files: '',
    };
  };
  const loadable = $derived(sourceCatalog.resources.filter((r) => allows(r, 'load')));
  let inputs = $state(untrack(() => [first(resource, version)]));
  let target = $state(untrack(() => dataset));
  let create = $state(false);
  let name = $state('');

  const writable = $derived(app.datasets.filter((d) => auth.can(d.name, 'write')));
  const canCreate = $derived(auth.serverAdmin);

  const fileCount = (i: LoadInput): number => {
    const r = sourceCatalog.find(i.resource);
    return (r && findVersion(r, i.version)?.distributions?.length) ?? 0;
  };

  /** What the review describes and the load sends, whatever the form says by then. */
  type Request = {
    recipe: SourceRecipe;
    resources: string[];
    dataset: string;
    create: boolean;
  };
  type Review = {
    request: Request;
    plan: SourceLoadPlan;
    /** The quads that each target graph holds now, for the graphs that exist. */
    replaced: { graph: string; quads: number }[];
    /** The head that the replacement is confirmed against. */
    ifMatch?: string;
  };
  let review = $state.raw<Review | null>(null);
  let confirmed = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  const problem = $derived.by(() => {
    for (const i of inputs) {
      if (!i.resource || !i.version) return 'Choose a source and a version for every graph.';
      if (!sourceCatalog.permits([i.resource], 'load'))
        return `Your access does not allow loading ${i.resource}.`;
      const g = graphProblem(i.graph);
      if (g) return g;
    }
    return (create ? name : target) ? null : 'Choose a dataset.';
  });

  async function preview() {
    error = problem;
    if (error) return;
    busy = true;
    const request: Request = {
      recipe: loadRecipeOf($state.snapshot(inputs)),
      resources: [...new Set(inputs.map((i) => i.resource))],
      dataset: create ? name : target,
      create,
    };
    try {
      const plan = await planLoad(request.recipe);
      if (request.create) {
        review = { request, plan, replaced: [] };
      } else {
        // the head first: a write in between then fails the condition instead of being lost
        const branches = await api.branches(request.dataset);
        const main = branches.branches.find((b) => b.name === 'main');
        const stats = await api.datasetStats(request.dataset);
        const graphs = new Set(plan.files.map((f) => f.graph));
        const replaced = stats.graphs.flatMap((g) =>
          g.name && g.quads > 0 && graphs.has(g.name) ? [{ graph: g.name, quads: g.quads }] : [],
        );
        review = {
          request,
          plan,
          replaced,
          // Only a replacement was confirmed against a head. A load into empty graphs does
          // not fail because of an unrelated commit during a long transfer.
          ifMatch:
            replaced.length && main
              ? revisionTag({
                  datasetId: branches.datasetId,
                  branchId: main.id,
                  commit: main.head,
                })
              : undefined,
        };
      }
      confirmed = false;
    } catch (e) {
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }

  async function load() {
    if (!review) return;
    const { request, ifMatch } = review;
    const { recipe, resources, dataset: ds } = request;
    busy = true;
    error = null;
    try {
      sourceCatalog.demand(resources, 'load');
      if (request.create) {
        await api.createDataset(ds, 'persistent');
        // a refusal from here on leaves the new dataset, which the form then names
        target = ds;
        create = false;
        // a lost grant drops the review, and its spread would bring back only a part of it
        if (review) review = { ...review, request: { ...request, create: false } };
        await app.refreshDatasets();
        if (!review || !sourceCatalog.permits(resources, 'load'))
          throw new Error(
            `The dataset ${ds} was created, but your access to a source of this load changed, so nothing was loaded.`,
          );
      }
      await startSourceTask(resources, 'load', () => loadRecipe(ds, recipe, ifMatch));
      onclose();
    } catch (e) {
      error = sourceError(e);
      // the graphs changed since the review, so it no longer says what is replaced
      if (e instanceof api.ApiError && e.status === 412) review = null;
    } finally {
      busy = false;
    }
  }

  // the dialog can outlive the grant on one of several sources
  $effect(() => {
    if (!review || sourceCatalog.permits(review.request.resources, 'load')) return;
    review = null;
    error = 'Your access to a source of this load changed, so nothing was sent.';
  });

  const bytes = $derived(review?.plan.files.reduce((n, f) => n + (f.byteSize ?? 0), 0) ?? 0);
  const unsized = $derived(review?.plan.files.some((f) => f.byteSize == null) ?? false);
  const before = $derived(
    new Map((review?.replaced ?? []).map((r) => [r.graph, r.quads] as const)),
  );
</script>

<Modal
  open
  title={review ? 'Review the load' : 'Load into a dataset'}
  width={640}
  {onclose}
  closeDisabled={busy}
>
  {#if !review}
    <form
      id="load-source"
      inert={busy}
      onsubmit={(e) => {
        e.preventDefault();
        void preview();
      }}
    >
      {#each inputs as input, i (i)}
        <fieldset>
          <legend>Graph {i + 1}</legend>
          <div class="two">
            <label class="field"
              >Source
              <select
                class="select"
                value={input.resource}
                onchange={(e) =>
                  (inputs[i] = { ...first(e.currentTarget.value), graph: input.graph })}
              >
                <option value="">Choose a source</option>
                {#each loadable as r (r.id)}<option value={r.id}>{r.title}</option>{/each}
              </select></label
            >
            <label class="field"
              >Version
              <select class="select" bind:value={input.version}>
                <option value="">Choose a version</option>
                {#each sourceCatalog.find(input.resource)?.versions ?? [] as v (v.version)}
                  {#if !v.retired}<option value={v.version}>{v.version}</option>{/if}
                {/each}
              </select></label
            >
          </div>
          <label class="field"
            >Target graph <input
              class="input mono"
              bind:value={input.graph}
              required
              placeholder="https://example.org/graph"
            /></label
          >
          {#if fileCount(input) > 1}
            <label class="field"
              >File name pattern <input
                class="input mono"
                bind:value={input.files}
                placeholder="*.nt.gz"
              /></label
            >
          {/if}
          {#if inputs.length > 1}
            <button
              type="button"
              class="btn sm"
              onclick={() => (inputs = inputs.filter((_, j) => j !== i))}
              >Remove graph {i + 1}</button
            >
          {/if}
        </fieldset>
      {/each}
      <div>
        <button type="button" class="btn sm" onclick={() => (inputs = [...inputs, first('')])}
          >Add another graph</button
        >
      </div>
      {#if create}
        <label class="field"
          >New dataset <input class="input mono" bind:value={name} required /></label
        >
      {:else}
        <label class="field"
          >Dataset
          <select class="select" bind:value={target} required>
            <option value="">Choose a dataset</option>
            {#each writable as d (d.name)}<option value={d.name}>{d.name}</option>{/each}
          </select></label
        >
      {/if}
      {#if canCreate}
        <label class="form-row"
          ><input type="checkbox" bind:checked={create} /> Create a new dataset</label
        >
      {/if}
    </form>
  {:else}
    <p>
      {fmtCount(review.plan.files.length, 'file')}{bytes
        ? ` with ${unsized ? 'at least ' : ''}${fmtBytes(bytes)}`
        : ''} into {review.request.create ? 'the new dataset' : 'the dataset'}
      <strong class="mono">{review.request.dataset}</strong>, in one commit.
    </p>
    <ul>
      {#each review.plan.files as f, i (i)}
        <li>
          <span class="mono">{f.graph}</span>
          {#if before.has(f.graph)}<span class="badge warn"
              >replaces {fmtCount(before.get(f.graph) ?? 0, 'quad')}</span
            >{:else}<span class="badge">new graph</span>{/if}
          <span class="muted"
            >from {f.source.resource}
            {f.source.version}, <span class="mono">{f.url}</span></span
          >
        </li>
      {/each}
    </ul>
    {#if review.replaced.length}
      <label class="confirm"
        ><input type="checkbox" bind:checked={confirmed} /> Replace the current content of
        {fmtCount(review.replaced.length, 'graph')}</label
      >
    {/if}
  {/if}
  {#if error}<div class="error-box" role="alert">{error}</div>{/if}
  {#snippet actions()}
    {#if review}
      <button
        class="btn"
        onclick={() => {
          review = null;
          error = null;
        }}
        disabled={busy}>Back</button
      >
      <button
        class="btn primary"
        onclick={load}
        disabled={busy || (review.replaced.length > 0 && !confirmed)}
        >{review.request.create ? 'Create and load' : 'Start load'}</button
      >
    {:else}
      <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
      <button class="btn primary" form="load-source" disabled={busy}>Review load</button>
    {/if}
  {/snippet}
</Modal>

<style>
  form {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  .two {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 12rem), 1fr));
    gap: var(--sp-3);
  }
  fieldset {
    display: grid;
    gap: var(--sp-3);
    min-width: 0;
    margin: 0;
    padding: var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
  }
  legend {
    padding: 0 var(--sp-1);
    font-size: var(--fs-sm);
    font-weight: 600;
  }
  p {
    margin: 0;
  }
  ul {
    display: grid;
    gap: var(--sp-2);
    max-height: 18rem;
    overflow: auto;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    overflow-wrap: anywhere;
  }
  li > .muted {
    display: block;
    font-size: var(--fs-sm);
  }
  .confirm {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    font-weight: 500;
  }
</style>
