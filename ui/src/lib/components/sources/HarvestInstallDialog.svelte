<script lang="ts">
  // Dry-run preview and execution for fetching or installing a harvested external registry
  // candidate. No catalog or dataset mutation happens until the user confirms the dry-run plan.
  import { untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { fmtBytes, fmtCount } from '$lib/format';
  import { revisionTag } from '$lib/reviewed-revision';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { sourceLeases, sourceTarget } from '$lib/source-leases.svelte';
  import { startSourceTask } from '$lib/source-tasks.svelte';
  import {
    allows,
    allowsVersion,
    candidateDefaultGraph,
    candidateDefaultKind,
    candidateOptionalMeta,
    distributionFormatLabel,
    findVersion,
    graphProblem,
    loadRecipeOf,
    mayCreate,
    RESOURCE_ID,
    resourceCreate,
    resourceDraft,
    sourceError,
    versionDraft,
    versionInput,
    versionProblem,
    type VersionDraft,
  } from '$lib/sources';
  import {
    addVersion,
    createResource,
    fetchVersion,
    loadRecipe,
    planLoad,
    sourceUnauthorized,
    type HarvestCandidate,
    type Resource,
    type SourceLoadPlan,
    type SourceRecipe,
    type SourceTask,
  } from '$lib/sources-api';
  import Modal from '$components/Modal.svelte';

  let {
    candidate,
    mode = 'install',
    registry = '',
    onclose,
    onstarted,
  }: {
    candidate: HarvestCandidate;
    mode?: 'fetch' | 'install';
    registry?: string;
    onclose: () => void;
    onstarted?: (task: SourceTask) => void;
  } = $props();

  const lease = sourceLeases();
  const initialMeta = untrack(() => candidateOptionalMeta(candidate));
  const initialId = untrack(() => candidate.id);
  const initialVersion = untrack(() => candidate.version ?? 'latest');

  let actionMode = $state<'fetch' | 'install'>(untrack(() => mode));
  let id = $state(initialId);
  let kind = $state<Resource['kind']>(untrack(() => candidateDefaultKind(candidate)));
  let title = $state(untrack(() => candidate.title));
  let license = $state(initialMeta.license ?? '');
  let description = $state(initialMeta.description ?? '');
  let version = $state(initialVersion);
  let targetGraph = $state(untrack(() => candidateDefaultGraph(candidate)));
  let dataset = $state('');
  let createDataset = $state(false);
  let newDatasetName = $state('');

  const scopes = $derived(sourceCatalog.access?.create ?? []);
  const existing = $derived(sourceCatalog.find(id));
  const existingVersion = $derived(existing ? findVersion(existing, version) : undefined);
  const writableDatasets = $derived(app.datasets.filter((d) => auth.can(d.name, 'write')));
  const canCreateDataset = $derived(auth.serverAdmin);

  const builtVersion = $derived(
    versionDraft({
      version,
      distributions: candidate.distributions,
    }),
  );

  type RegistrationStep = 'create-resource' | 'add-version' | 'reuse-version';
  const registrationStep = $derived<RegistrationStep>(
    !existing ? 'create-resource' : !existingVersion ? 'add-version' : 'reuse-version',
  );

  const formProblem = $derived.by(() => {
    if (!id.trim()) return 'Enter a resource ID.';
    if (!RESOURCE_ID.test(id))
      return 'An ID has 1 to 64 letters, digits, dots, hyphens or underscores and starts with a letter or digit.';
    if (!candidate.distributions.length)
      return 'This registry entry lists no downloadable distributions.';
    if (registrationStep === 'create-resource') {
      if (!mayCreate(scopes, id))
        return scopes.length
          ? `Your grants let you register ${scopes.join(', ')}. Adjust the ID to match.`
          : 'A read-write catalog grant is required to register new resources.';
      if (!title.trim()) return 'Enter a title for the resource.';
    } else if (registrationStep === 'add-version') {
      if (!allows(existing, 'add-version'))
        return `Your access does not allow adding a version to ${id}.`;
    } else if (existing && existingVersion) {
      if (existingVersion.retired)
        return `Version ${version} of ${id} is retired. Choose a different version identifier.`;
      const needed = actionMode === 'fetch' ? 'fetch' : 'load';
      if (!allowsVersion(existing, existingVersion, needed))
        return `Your access does not allow ${needed === 'fetch' ? 'fetching' : 'loading'} ${id} ${version}.`;
    }
    const vProblem = versionProblem(builtVersion, sourceCatalog.admin);
    if (vProblem) return vProblem;
    if (actionMode === 'install') {
      const gProblem = graphProblem(targetGraph);
      if (gProblem) return gProblem;
      if (createDataset) {
        if (!canCreateDataset) return 'Only server administrators can create a dataset.';
        if (!newDatasetName.trim()) return 'Enter a name for the new dataset.';
      } else {
        if (!writableDatasets.length)
          return 'Write access to a dataset is required to install this resource.';
        if (!dataset) return 'Choose a target dataset.';
      }
    }
    return null;
  });

  type PlannedFile = {
    url: string;
    format: string;
    byteSize?: number | null;
    sha256?: string;
    graph?: string;
  };
  type DryRunPreview = {
    mode: 'fetch' | 'install';
    registrationStep: RegistrationStep;
    resourceId: string;
    kind: Resource['kind'];
    title: string;
    license: string;
    description: string;
    version: string;
    versionDraft: VersionDraft;
    versionBody: ReturnType<typeof versionInput>;
    files: PlannedFile[];
    dataset: string;
    createDataset: boolean;
    stay: number | null;
    datasetId?: string;
    targetGraph: string;
    recipe?: SourceRecipe;
    plan?: SourceLoadPlan;
    replaced: { graph: string; quads: number }[];
    ifMatch?: string;
  };

  let previewData = $state.raw<DryRunPreview | null>(null);
  let confirmed = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  function allowedToRun(p: DryRunPreview): boolean {
    void app.datasets;
    const current = sourceCatalog.find(p.resourceId);
    const currentVer = current ? findVersion(current, p.version) : undefined;
    const catalogOk = !current
      ? mayCreate(scopes, p.resourceId)
      : !currentVer
        ? allows(current, 'add-version')
        : allowsVersion(current, currentVer, p.mode === 'fetch' ? 'fetch' : 'load');
    if (!catalogOk) return false;
    if (p.mode === 'fetch') return true;
    return p.createDataset
      ? auth.serverAdmin && app.datasetStay(p.dataset) === null
      : p.stay !== null &&
          app.datasetStay(p.dataset) === p.stay &&
          auth.holder(p.dataset, 'write') !== null;
  }

  async function runDryRun(event: SubmitEvent) {
    event.preventDefault();
    if (busy || previewData) return;
    error = formProblem;
    if (error) return;

    const dsName = createDataset ? newDatasetName.trim() : dataset;
    const stay = actionMode === 'install' && !createDataset ? app.datasetStay(dsName) : null;
    const datasetId =
      actionMode === 'install' && !createDataset
        ? app.datasets.find((d) => d.name === dsName)?.id
        : undefined;
    const step = registrationStep;
    const vDraft = $state.snapshot(builtVersion);
    const vBody = versionInput(vDraft);

    const candidatePreview: DryRunPreview = {
      mode: actionMode,
      registrationStep: step,
      resourceId: id.trim(),
      kind,
      title: title.trim(),
      license: license.trim(),
      description: description.trim(),
      version: version.trim(),
      versionDraft: vDraft,
      versionBody: vBody,
      files: candidate.distributions.map((d) => ({
        url: d.url,
        format: distributionFormatLabel(d),
        byteSize: d.byteSize ?? null,
        sha256: d.sha256,
        graph: actionMode === 'install' ? targetGraph.trim() : undefined,
      })),
      dataset: dsName,
      createDataset: actionMode === 'install' && createDataset,
      stay,
      datasetId,
      targetGraph: targetGraph.trim(),
      replaced: [],
    };

    const access = lease(() => allowedToRun(candidatePreview));
    if (!access) {
      error = 'Check your access before previewing this operation.';
      return;
    }

    busy = true;
    error = null;
    try {
      if (candidatePreview.mode === 'install') {
        const recipe = loadRecipeOf([
          {
            resource: candidatePreview.resourceId,
            version: candidatePreview.version,
            graph: candidatePreview.targetGraph,
            files: '',
          },
        ]);
        candidatePreview.recipe = recipe;

        if (step === 'reuse-version') {
          const serverPlan = await planLoad(recipe, access.beforeSend);
          if (!access.stands()) return;
          candidatePreview.plan = serverPlan;
          candidatePreview.files = serverPlan.files.map((f) => ({
            url: f.url ?? f.sha256 ?? candidatePreview.resourceId,
            format: distributionFormatLabel({ url: f.url ?? '' }),
            byteSize: f.byteSize ?? null,
            sha256: f.sha256,
            graph: f.graph,
          }));
        }

        if (!candidatePreview.createDataset) {
          const onUnauthorized = sourceUnauthorized();
          const branches = await api.branches(
            candidatePreview.dataset,
            undefined,
            undefined,
            access.beforeSend,
            onUnauthorized,
          );
          if (!access.stands()) return;
          if (
            candidatePreview.datasetId !== undefined &&
            candidatePreview.datasetId !== branches.datasetId
          ) {
            dataset = '';
            error = 'The dataset changed. Select it again and run the dry-run preview.';
            return;
          }
          const main = branches.branches.find((b) => b.name === 'main');
          const stats = await api.datasetStats(
            candidatePreview.dataset,
            undefined,
            undefined,
            undefined,
            onUnauthorized,
          );
          if (!access.stands()) return;
          const targetSet = new Set(
            candidatePreview.files
              .map((f) => f.graph)
              .filter((g): g is string => typeof g === 'string' && g.length > 0),
          );
          const replaced = stats.graphs.flatMap((g) =>
            g.name && g.quads > 0 && targetSet.has(g.name)
              ? [{ graph: g.name, quads: g.quads }]
              : [],
          );
          candidatePreview.replaced = replaced;
          candidatePreview.ifMatch =
            replaced.length && main
              ? revisionTag({
                  datasetId: branches.datasetId,
                  branchId: main.id,
                  commit: main.head,
                })
              : undefined;
        }
      }

      if (!access.stands()) return;
      previewData = candidatePreview;
      confirmed = false;
    } catch (e) {
      if (!access.stands()) return;
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }

  async function execute() {
    if (busy || !previewData || (previewData.replaced.length > 0 && !confirmed)) return;
    const plan = previewData;
    const access = lease();
    if (!access || !allowedToRun(plan)) return;

    busy = true;
    error = null;
    try {
      const current = sourceCatalog.find(plan.resourceId);
      const currentVer = current ? findVersion(current, plan.version) : undefined;
      if (!current) {
        const draft = resourceDraft({
          title: plan.title,
          license: plan.license || undefined,
          description: plan.description || undefined,
        });
        await createResource(
          resourceCreate(plan.resourceId, plan.kind, draft, plan.versionDraft),
          access.beforeSend,
        );
        if (!access.stands()) return;
        await sourceCatalog.changed();
        if (!access.stands()) return;
      } else if (!currentVer) {
        await addVersion(plan.resourceId, plan.versionBody, access.beforeSend);
        if (!access.stands()) return;
        await sourceCatalog.changed();
        if (!access.stands()) return;
      }

      if (plan.mode === 'fetch') {
        const task = await startSourceTask(
          [plan.resourceId],
          'fetch',
          (send) => fetchVersion(plan.resourceId, plan.version, send),
          undefined,
          access.beforeSend,
        );
        if (access.stands()) {
          onstarted?.(task);
          onclose();
        }
        return;
      }

      const ds = plan.dataset;
      if (plan.createDataset) {
        const made = await api.createDataset(
          ds,
          'persistent',
          {},
          {
            onUnauthorized: sourceUnauthorized(),
            beforeSend: () => {
              access.beforeSend();
              if (!previewData || !allowedToRun(plan))
                throw new Error('The plan must be previewed again.');
            },
          },
        );
        if (!access.stands()) return;
        dataset = ds;
        createDataset = false;
        await app.refreshDatasets();
        if (!access.stands()) return;
        if (!sourceCatalog.permits([plan.resourceId], 'load'))
          throw new Error(
            `The dataset ${ds} was created, but your access to ${plan.resourceId} changed, so nothing was loaded.`,
          );
        const listed = app.datasets.find((d) => d.name === ds);
        if (!listed || (made.id && made.id !== listed.id))
          throw new Error(
            `The dataset ${ds} was created, but its identity could not be confirmed. Preview again.`,
          );
      }

      const recipe =
        plan.recipe ??
        loadRecipeOf([
          {
            resource: plan.resourceId,
            version: plan.version,
            graph: plan.targetGraph,
            files: '',
          },
        ]);
      await planLoad(recipe, access.beforeSend);
      if (!access.stands()) return;

      const task = await startSourceTask(
        [plan.resourceId],
        'load',
        (send) => loadRecipe(ds, recipe, plan.ifMatch, send),
        sourceTarget(ds, 'load'),
        access.beforeSend,
      );
      if (access.stands()) {
        onstarted?.(task);
        onclose();
      }
    } catch (e) {
      if (!access.stands()) return;
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
      if (e instanceof api.ApiError && e.status === 412) previewData = null;
    } finally {
      busy = false;
    }
  }

  $effect(() => {
    if (!previewData || allowedToRun(previewData)) return;
    if (
      busy &&
      previewData.createDataset &&
      sourceCatalog.permits([previewData.resourceId], 'load')
    )
      return;
    previewData = null;
    error = 'The dataset or your access changed. Preview the plan again.';
  });

  const totalBytes = $derived(
    previewData?.files.reduce((sum, f) => sum + (f.byteSize ?? 0), 0) ?? 0,
  );
  const unsizedFiles = $derived(previewData?.files.some((f) => f.byteSize == null) ?? false);
  const replacedMap = $derived(
    new Map((previewData?.replaced ?? []).map((r) => [r.graph, r.quads] as const)),
  );
</script>

<Modal
  open
  title={previewData
    ? previewData.mode === 'fetch'
      ? 'Dry-run preview: fetch to store'
      : 'Dry-run preview: install into dataset'
    : `Prepare ${candidate.title}`}
  width={660}
  {onclose}
  closeDisabled={busy}
>
  {#if !previewData}
    <form id="harvest-action-form" class="stack" inert={busy} onsubmit={runDryRun}>
      <p class="muted small">
        {#if registry}From external registry <strong class="mono">{registry}</strong>.
        {/if}Review the catalog metadata and run a dry-run preview before any resource is registered
        or loaded.
      </p>

      <fieldset class="mode-group">
        <legend>Operation</legend>
        <label class="mode-choice">
          <input type="radio" name="harvest-mode" value="fetch" bind:group={actionMode} />
          <span>
            <strong>Fetch to source store</strong>
            <span class="faint small block"
              >Download and verify distributions without modifying a dataset.</span
            >
          </span>
        </label>
        <label class="mode-choice">
          <input type="radio" name="harvest-mode" value="install" bind:group={actionMode} />
          <span>
            <strong>Install into dataset</strong>
            <span class="faint small block"
              >Download, verify and load distributions into a named graph in one commit.</span
            >
          </span>
        </label>
      </fieldset>

      <div class="two">
        <label class="field">
          Resource ID
          <input class="input mono" bind:value={id} required />
        </label>
        <label class="field">
          Version
          <input class="input mono" bind:value={version} required />
        </label>
      </div>

      {#if registrationStep === 'reuse-version'}
        <p class="small muted">
          <span class="badge ok">already registered</span>
          Resource <span class="mono">{id}</span> version <span class="mono">{version}</span> is already
          in the catalog and will be reused.
        </p>
      {:else if registrationStep === 'add-version'}
        <p class="small muted">
          <span class="badge info">new version</span>
          Resource <span class="mono">{id}</span> exists; version
          <span class="mono">{version}</span> will be added before
          {actionMode === 'fetch' ? 'fetching' : 'installing'}.
        </p>
      {:else}
        <div class="two">
          <label class="field">
            Title
            <input class="input" bind:value={title} required />
          </label>
          <label class="field">
            Kind
            <select class="select" bind:value={kind}>
              <option value="source">Source</option>
              <option value="vocabulary">Vocabulary</option>
              <option value="dataset">Dataset</option>
            </select>
          </label>
        </div>
        <div class="two">
          <label class="field">
            Licence (optional)
            <input class="input" bind:value={license} placeholder="e.g. CC-BY-4.0" />
          </label>
          <label class="field">
            Description (optional)
            <input class="input" bind:value={description} placeholder="Short summary" />
          </label>
        </div>
      {/if}

      {#if actionMode === 'install'}
        <fieldset class="stack">
          <legend>Dataset target</legend>
          {#if createDataset}
            <label class="field">
              New dataset name
              <input class="input mono" bind:value={newDatasetName} required />
            </label>
          {:else}
            <label class="field">
              Dataset
              <select class="select" bind:value={dataset} required>
                <option value="">Choose a dataset</option>
                {#each writableDatasets as d (d.name)}
                  <option value={d.name}>{d.name}</option>
                {/each}
              </select>
            </label>
            {#if !writableDatasets.length}
              <p class="small warn">
                You do not have write access to any existing dataset.
                {#if canCreateDataset}Create a new dataset below or choose Fetch instead.{:else}Choose
                  Fetch to store instead.{/if}
              </p>
            {/if}
          {/if}
          {#if canCreateDataset}
            <label class="form-row">
              <input type="checkbox" bind:checked={createDataset} /> Create a new dataset
            </label>
          {/if}
          <label class="field">
            Target named graph
            <input
              class="input mono"
              bind:value={targetGraph}
              required
              placeholder="https://example.org/graph"
            />
          </label>
        </fieldset>
      {/if}

      <div class="dist-summary">
        <span class="small muted"
          >Distributions ({fmtCount(candidate.distributions.length, 'file')})</span
        >
        <ul>
          {#each candidate.distributions as d, i (i)}
            <li>
              <span class="mono wrap">{d.url}</span>
              <span class="badge">{distributionFormatLabel(d)}</span>
              <span class="faint small"
                >{d.byteSize != null ? fmtBytes(d.byteSize) : 'Size unknown'}</span
              >
            </li>
          {/each}
        </ul>
      </div>
    </form>
  {:else}
    <div class="stack" data-testid="harvest-dry-run">
      <div class="plan-banner">
        <strong>Dry-run preview</strong> — no catalog records or dataset graphs have been modified yet.
      </div>

      <dl class="facts">
        <div>
          <dt>Catalog change</dt>
          <dd>
            {#if previewData.registrationStep === 'create-resource'}
              Register new {previewData.kind}
              <span class="mono">{previewData.resourceId}</span> (version
              <span class="mono">{previewData.version}</span>)
            {:else if previewData.registrationStep === 'add-version'}
              Add version <span class="mono">{previewData.version}</span> to
              <span class="mono">{previewData.resourceId}</span>
            {:else}
              Reuse existing <span class="mono">{previewData.resourceId}</span>
              <span class="mono">{previewData.version}</span> (no catalog write)
            {/if}
          </dd>
        </div>
        <div>
          <dt>Operation</dt>
          <dd>
            {#if previewData.mode === 'fetch'}
              Fetch {fmtCount(previewData.files.length, 'file')} into the source store
            {:else}
              Load {fmtCount(previewData.files.length, 'file')} into
              {previewData.createDataset ? 'new dataset' : 'dataset'}
              <strong class="mono">{previewData.dataset}</strong>
            {/if}
            {#if totalBytes > 0}
              ({unsizedFiles ? 'at least ' : ''}{fmtBytes(totalBytes)})
            {/if}
          </dd>
        </div>
      </dl>

      <ul class="file-list" aria-label="Planned distributions">
        {#each previewData.files as f, i (i)}
          <li>
            {#if f.graph}
              <div class="row-inline">
                <span class="mono wrap">{f.graph}</span>
                {#if replacedMap.has(f.graph)}
                  <span class="badge warn"
                    >replaces {fmtCount(replacedMap.get(f.graph) ?? 0, 'quad')}</span
                  >
                {:else}
                  <span class="badge ok">new graph</span>
                {/if}
              </div>
            {/if}
            <div class="row-inline small muted">
              <span class="mono wrap">{f.url}</span>
              <span class="badge">{f.format}</span>
              <span>{f.byteSize != null ? fmtBytes(f.byteSize) : 'Size unknown'}</span>
            </div>
          </li>
        {/each}
      </ul>

      {#if previewData.replaced.length > 0}
        <label class="confirm">
          <input type="checkbox" bind:checked={confirmed} />
          Replace the current content of {fmtCount(previewData.replaced.length, 'graph')}
        </label>
      {/if}
    </div>
  {/if}

  {#if error}<div class="error-box" role="alert">{error}</div>{/if}

  {#snippet actions()}
    {#if previewData}
      <button
        type="button"
        class="btn"
        onclick={() => {
          previewData = null;
          error = null;
        }}
        disabled={busy}>Back</button
      >
      <button
        type="button"
        class="btn primary"
        onclick={execute}
        disabled={busy || (previewData.replaced.length > 0 && !confirmed)}
      >
        {#if busy}<span class="spinner"></span>{/if}
        {#if previewData.mode === 'fetch'}
          {previewData.registrationStep === 'reuse-version' ? 'Start fetch' : 'Register & fetch'}
        {:else if previewData.createDataset}
          Create & install
        {:else}
          {previewData.registrationStep === 'reuse-version'
            ? 'Start install'
            : 'Register & install'}
        {/if}
      </button>
    {:else}
      <button type="button" class="btn" onclick={onclose} disabled={busy}>Cancel</button>
      <button
        type="submit"
        class="btn primary"
        form="harvest-action-form"
        disabled={busy || !!formProblem}
      >
        {#if busy}<span class="spinner"></span>{/if} Preview plan
      </button>
    {/if}
  {/snippet}
</Modal>

<style>
  .stack {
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
    gap: var(--sp-2);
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
  .mode-group {
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 13rem), 1fr));
  }
  .mode-choice {
    display: flex;
    align-items: flex-start;
    gap: var(--sp-2);
    cursor: pointer;
  }
  .block {
    display: block;
  }
  .small {
    font-size: var(--fs-sm);
  }
  .warn {
    color: var(--warn);
  }
  .wrap {
    overflow-wrap: anywhere;
  }
  .plan-banner {
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
    font-size: var(--fs-sm);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 14rem), 1fr));
    gap: var(--sp-3);
    margin: 0;
  }
  dt {
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .dist-summary ul,
  .file-list {
    display: grid;
    gap: var(--sp-2);
    max-height: 12rem;
    overflow: auto;
    margin: var(--sp-1) 0 0;
    padding: 0;
    list-style: none;
  }
  .dist-summary li,
  .file-list li {
    display: grid;
    gap: 4px;
    padding: var(--sp-2);
    border: 1px solid var(--border);
    border-radius: var(--r);
  }
  .row-inline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  .confirm {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    font-weight: 500;
  }
  p {
    margin: 0;
  }
</style>
