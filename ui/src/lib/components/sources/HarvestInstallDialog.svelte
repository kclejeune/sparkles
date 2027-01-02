<script lang="ts">
  // Dry-run preview and execution for fetching or installing a harvested external registry
  // candidate. No catalog or dataset mutation happens until the user confirms the dry-run plan,
  // except for "Fetch & pin checksum": a file without a checksum has nothing to be verified
  // against, so the user may have the server download it once and record its digest first. That
  // registers the version at once, and it stays registered without a checksum when the download
  // does not succeed.
  import { onMount, untrack } from 'svelte';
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
    candidateResourceId,
    candidateVersion,
    distributionFormatLabel,
    distributionsPinned,
    findVersion,
    graphProblem,
    isValidSha256,
    loadRecipeOf,
    mayCreate,
    normalizeRdfFormat,
    RESOURCE_ID,
    resourceCreate,
    resourceDraft,
    sizeUnknown,
    sourceError,
    taskOutcome,
    tooManyFilesText,
    transferText,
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
    pinVersion,
    planLoad,
    probeSizes,
    readResource,
    sourceUnauthorized,
    type HarvestCandidate,
    type Resource,
    type ResourceVersion,
    type SourceLoadPlan,
    type SourceRecipe,
    type SourceTask,
  } from '$lib/sources-api';
  import { taskActive, taskFeed } from '$lib/tasks.svelte';
  import Modal from '$components/Modal.svelte';

  let {
    candidate,
    mode = 'install',
    registry = '',
    onclose,
    onstarted,
    onregister,
  }: {
    candidate: HarvestCandidate;
    mode?: 'fetch' | 'install';
    registry?: string;
    onclose: () => void;
    onstarted?: (task: SourceTask) => void;
    onregister?: (candidate: HarvestCandidate) => void;
  } = $props();

  const lease = sourceLeases();
  const initialMeta = untrack(() => candidateOptionalMeta(candidate));
  const initialId = untrack(() => candidateResourceId(candidate));
  const initialVersion = untrack(() => candidateVersion(candidate));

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
  const effectiveKind = $derived<Resource['kind']>(existing ? existing.kind : kind);
  const effectiveDistributions = $derived(
    registrationStep === 'reuse-version'
      ? (existingVersion?.distributions ?? [])
      : candidate.distributions,
  );
  const missingDigests = $derived(
    effectiveDistributions.length > 0 && !distributionsPinned(effectiveDistributions),
  );

  /** What keeps the resource and the version from being registered or reused. */
  const registrationProblem = $derived.by(() => {
    if (!id.trim()) return 'Enter a resource ID.';
    if (!RESOURCE_ID.test(id))
      return 'An ID has 1 to 64 letters, digits, dots, hyphens or underscores and starts with a letter or digit.';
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
    if (actionMode === 'install' && effectiveKind === 'dataset') {
      return existing
        ? `Resource ${id} has kind dataset and cannot be installed as a recipe input. Switch to Fetch instead.`
        : 'Dataset-kind resources cannot be installed as recipe inputs. Choose Source or Vocabulary, or switch to Fetch.';
    }
    if (candidate.omittedFiles && registrationStep !== 'reuse-version')
      return tooManyFilesText(candidate.omittedFiles);
    if (!effectiveDistributions.length) {
      return registrationStep === 'reuse-version'
        ? `Registered version ${version} of ${id} lists no downloadable distributions.`
        : 'This registry entry lists no downloadable distributions.';
    }
    if (registrationStep !== 'reuse-version') {
      const vProblem = versionProblem(builtVersion, sourceCatalog.admin);
      if (vProblem) return vProblem;
    }
    return null;
  });

  const formProblem = $derived.by(() => {
    if (registrationProblem) return registrationProblem;
    if (missingDigests) {
      return registrationStep === 'reuse-version'
        ? `Registered version ${version} of ${id} is missing verified SHA-256 digests and cannot be ${actionMode === 'fetch' ? 'fetched' : 'installed'}. Fetch and pin the checksum, or register a version with verified SHA-256 checksums first.`
        : 'The registry gives no SHA-256 checksum for this entry, so it cannot be fetched or installed directly. Fetch and pin the checksum, or register the resource with a checksum from the publisher.';
    }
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

  // --- trust on first use ----------------------------------------------------------------

  /** The pin that this dialog started, until its files have a checksum. */
  let pinStarted = $state.raw<SourceTask | null>(null);
  const pinTask = $derived(
    pinStarted &&
      ((taskFeed.tasks.find(
        (t) => t.id === pinStarted?.id && t.startedAt === pinStarted?.startedAt,
      ) as SourceTask | undefined) ??
        pinStarted),
  );
  const pinning = $derived(pinTask !== null && taskActive(pinTask));
  const pinFailure = $derived(
    pinTask && (pinTask.state === 'failed' || pinTask.state === 'cancelled') && missingDigests
      ? taskOutcome(pinTask)
      : null,
  );
  // the end of the task refreshes the catalog, which then shows the pinned version
  onMount(() => taskFeed.subscribe(() => {}));

  /**
   * Register the version without checksums if the catalog does not have it, and ask the
   * server to download its files and record what it found.
   */
  async function fetchAndPin() {
    if (busy || pinning || registrationProblem || !missingDigests) return;
    const resourceId = id.trim();
    const versionId = version.trim();
    const step = registrationStep;
    const may = () => {
      const current = sourceCatalog.find(resourceId);
      const currentVer = current ? findVersion(current, versionId) : undefined;
      if (!current) return mayCreate(scopes, resourceId);
      return currentVer
        ? allowsVersion(current, currentVer, 'fetch')
        : allows(current, 'add-version');
    };
    const access = lease(may);
    if (!access) {
      error = 'Check your access before fetching this resource.';
      return;
    }
    busy = true;
    error = null;
    let registered = false;
    try {
      const draft = $state.snapshot(builtVersion);
      if (step === 'create-resource') {
        await createResource(
          resourceCreate(
            resourceId,
            kind,
            resourceDraft({
              title: title.trim(),
              license: license.trim() || undefined,
              description: description.trim() || undefined,
            }),
            draft,
          ),
          access.beforeSend,
        );
        registered = true;
      } else if (step === 'add-version') {
        await addVersion(resourceId, versionInput(draft), access.beforeSend);
        registered = true;
      }
      if (registered) {
        await sourceCatalog.changed();
        if (!access.stands()) return;
      }
      const task = await startSourceTask(
        [resourceId],
        'fetch',
        (send) => pinVersion(resourceId, versionId, send),
        undefined,
        access.beforeSend,
      );
      if (!access.stands()) return;
      pinStarted = task;
      onstarted?.(task);
    } catch (e) {
      if (!access.stands()) return;
      sourceCatalog.noteFailure(e);
      error = registered
        ? `Registered ${resourceId} ${versionId} without a checksum, but the download did not start: ${sourceError(e)}`
        : sourceError(e);
    } finally {
      busy = false;
    }
  }

  // --- sizes -----------------------------------------------------------------------------

  /** What the origins said about the files that the registry gives no size for. */
  let probed = $state.raw<Record<string, { byteSize?: number; error?: string }>>({});
  let probing = $state(false);
  const unsized = $derived(sizeUnknown(effectiveDistributions).filter((url) => !probed[url]));

  async function checkSizes() {
    const access = lease(() => scopes.length > 0 || allows(existing, 'fetch'));
    if (!access || probing) return;
    probing = true;
    try {
      const { files } = await probeSizes([...new Set(unsized)].slice(0, 64), access.beforeSend);
      if (!access.stands()) return;
      probed = { ...probed, ...Object.fromEntries(files.map((f) => [f.url, f])) };
    } catch (e) {
      if (access.stands()) error = sourceError(e);
    } finally {
      probing = false;
    }
  }

  type PlannedFile = {
    source: { resource: string; version: string };
    url: string;
    format: string;
    rdfFormat: string;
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

  class PreviewDriftError extends Error {}

  function assertFreshDatasetHead(ds: string, head: unknown) {
    if (head === 0) return;
    if (typeof head === 'number' && Number.isSafeInteger(head) && head > 0) {
      throw new PreviewDriftError(
        `Dataset ${ds} was modified concurrently after creation (head is already revision ${head}), so nothing was loaded.`,
      );
    }
    throw new PreviewDriftError(
      `Could not verify the initial revision of newly created dataset ${ds}, so nothing was loaded.`,
    );
  }

  type FileParityItem = {
    source?: { resource: string; version: string };
    graph?: string;
    url: string;
    rdfFormat?: string | null;
    sha256?: string | null;
    byteSize?: number | null;
  };

  function fileSignatures(files: readonly FileParityItem[]): string[] {
    return files
      .map((f) => {
        const syntax = normalizeRdfFormat(f.rdfFormat, f.url);
        return JSON.stringify([
          f.source?.resource ?? '',
          f.source?.version ?? '',
          f.graph ?? '',
          f.url,
          syntax,
          (f.sha256 ?? '').trim().toLowerCase(),
          f.byteSize ?? null,
        ]);
      })
      .sort();
  }

  function filesMatch(a: readonly FileParityItem[], b: readonly FileParityItem[]): boolean {
    if (a.length !== b.length) return false;
    const left = fileSignatures(a);
    const right = fileSignatures(b);
    return left.every((entry, idx) => entry === right[idx]);
  }

  function registeredFilesFor(
    resourceId: string,
    v: ResourceVersion,
    opMode: 'fetch' | 'install',
    graph: string,
  ): PlannedFile[] {
    return (v.distributions ?? []).map((d) => ({
      source: { resource: resourceId, version: v.version },
      url: d.url,
      format: distributionFormatLabel(d),
      rdfFormat: normalizeRdfFormat(d.mediaType, d.url),
      byteSize: d.byteSize ?? null,
      sha256: d.sha256?.trim().toLowerCase(),
      graph: opMode === 'install' ? graph : undefined,
    }));
  }

  let previewData = $state.raw<DryRunPreview | null>(null);
  let confirmed = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  function catalogStepMatches(p: DryRunPreview): boolean {
    const current = sourceCatalog.find(p.resourceId);
    const currentVer = current ? findVersion(current, p.version) : undefined;
    const currentStep: RegistrationStep = !current
      ? 'create-resource'
      : !currentVer
        ? 'add-version'
        : 'reuse-version';
    if (currentStep !== p.registrationStep) return false;
    if (currentStep === 'create-resource') {
      if (p.mode === 'install' && p.kind === 'dataset') return false;
      return mayCreate(scopes, p.resourceId);
    }
    if (currentStep === 'add-version') {
      if (!current) return false;
      if (p.mode === 'install' && current.kind === 'dataset') return false;
      return allows(current, 'add-version');
    }
    if (!current || !currentVer) return false;
    if (p.mode === 'install' && current.kind === 'dataset') return false;
    if (!allowsVersion(current, currentVer, p.mode === 'fetch' ? 'fetch' : 'load')) return false;
    if (!distributionsPinned(currentVer.distributions ?? [])) return false;
    return filesMatch(p.files, registeredFilesFor(current.id, currentVer, p.mode, p.targetGraph));
  }

  function datasetTargetMatches(
    p: DryRunPreview,
    stay: number | null,
    datasetId: string | undefined,
    createdByRun: boolean,
    creatingNow: boolean,
  ): boolean {
    if (p.mode === 'fetch') return true;
    void app.datasets;
    if (p.createDataset && !createdByRun) {
      if (creatingNow) return auth.serverAdmin;
      return auth.serverAdmin && app.datasetStay(p.dataset) === null;
    }
    const currentId = app.datasets.find((d) => d.name === p.dataset)?.id;
    return (
      stay !== null &&
      app.datasetStay(p.dataset) === stay &&
      (datasetId === undefined || currentId === datasetId) &&
      auth.holder(p.dataset, 'write') !== null
    );
  }

  function allowedToRun(p: DryRunPreview): boolean {
    return catalogStepMatches(p) && datasetTargetMatches(p, p.stay, p.datasetId, false, false);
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
    const resolvedKind = effectiveKind;
    const trimmedId = id.trim();
    const trimmedVersion = version.trim();
    const trimmedGraph = targetGraph.trim();
    const vDraft = $state.snapshot(builtVersion);
    const vBody = versionInput(vDraft);
    const previewFiles: PlannedFile[] =
      step === 'reuse-version' && existingVersion
        ? registeredFilesFor(trimmedId, existingVersion, actionMode, trimmedGraph)
        : candidate.distributions.map((d) => ({
            source: { resource: trimmedId, version: trimmedVersion },
            url: d.url,
            format: distributionFormatLabel(d),
            rdfFormat: normalizeRdfFormat(d.mediaType, d.url),
            byteSize: d.byteSize ?? null,
            sha256: d.sha256?.trim().toLowerCase(),
            graph: actionMode === 'install' ? trimmedGraph : undefined,
          }));

    const candidatePreview: DryRunPreview = {
      mode: actionMode,
      registrationStep: step,
      resourceId: trimmedId,
      kind: resolvedKind,
      title: title.trim(),
      license: license.trim(),
      description: description.trim(),
      version: trimmedVersion,
      versionDraft: vDraft,
      versionBody: vBody,
      files: previewFiles,
      dataset: dsName,
      createDataset: actionMode === 'install' && createDataset,
      stay,
      datasetId,
      targetGraph: trimmedGraph,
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
          const serverFiles: PlannedFile[] = serverPlan.files.map((f) => ({
            source: { resource: f.source.resource, version: f.source.version },
            url: f.url,
            format: f.rdfFormat || distributionFormatLabel({ url: f.url }),
            rdfFormat: normalizeRdfFormat(f.rdfFormat),
            byteSize: f.byteSize ?? null,
            sha256: f.sha256?.trim().toLowerCase(),
            graph: f.graph,
          }));
          if (!filesMatch(candidatePreview.files, serverFiles)) {
            void sourceCatalog.changed();
            error =
              'The registered version changed on the server. Review the updated catalog and preview again.';
            return;
          }
          candidatePreview.plan = serverPlan;
          candidatePreview.files = serverFiles;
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
          if (candidatePreview.datasetId === undefined && branches.datasetId) {
            candidatePreview.datasetId = branches.datasetId;
          }
          const main = branches.branches.find((b) => b.name === 'main');
          if (!main) {
            error = `Could not determine the reviewed revision of dataset ${candidatePreview.dataset}.`;
            return;
          }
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
          candidatePreview.ifMatch = revisionTag({
            datasetId: branches.datasetId,
            branchId: main.id,
            commit: main.head,
          });
        }
      } else if (step === 'reuse-version') {
        const { resource: liveResource } = await readResource(candidatePreview.resourceId, {
          beforeSend: access.beforeSend,
        });
        if (!access.stands()) return;
        const liveVer = findVersion(liveResource, candidatePreview.version);
        if (
          !liveVer ||
          liveVer.retired ||
          !allowsVersion(liveResource, liveVer, 'fetch') ||
          !distributionsPinned(liveVer.distributions ?? []) ||
          !filesMatch(
            candidatePreview.files,
            registeredFilesFor(liveResource.id, liveVer, 'fetch', ''),
          )
        ) {
          void sourceCatalog.changed();
          error =
            'The registered version changed on the server. Review the updated catalog and preview again.';
          return;
        }
      }

      if (!access.stands()) return;
      previewData = candidatePreview;
      confirmed = false;
    } catch (e) {
      if (!access.stands()) return;
      if (e instanceof api.ApiError && e.status === 404) void sourceCatalog.changed();
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }

  async function execute() {
    if (busy || !previewData || (previewData.replaced.length > 0 && !confirmed)) return;
    const plan = previewData;
    const viewAccess = lease();
    if (!viewAccess) return;

    let catalogRegisteredByRun = false;
    let creatingDatasetNow = false;
    let datasetCreatedByRun = false;
    let targetStay: number | null = plan.stay;
    let targetDatasetId: string | undefined = plan.datasetId;
    const completedMutations: string[] = [];

    const catalogStillValid = () => {
      if (!catalogRegisteredByRun) return catalogStepMatches(plan);
      const current = sourceCatalog.find(plan.resourceId);
      const currentVer = current ? findVersion(current, plan.version) : undefined;
      if (!current || !currentVer) return false;
      if (plan.mode === 'install' && current.kind === 'dataset') return false;
      if (!allowsVersion(current, currentVer, plan.mode === 'fetch' ? 'fetch' : 'load'))
        return false;
      return (
        distributionsPinned(currentVer.distributions ?? []) &&
        filesMatch(
          plan.files,
          registeredFilesFor(current.id, currentVer, plan.mode, plan.targetGraph),
        )
      );
    };

    const datasetStillValid = () =>
      datasetTargetMatches(
        plan,
        targetStay,
        targetDatasetId,
        datasetCreatedByRun,
        creatingDatasetNow,
      );

    const execAccess = lease(() => catalogStillValid() && datasetStillValid());
    if (!execAccess) {
      previewData = null;
      confirmed = false;
      error = 'The catalog, dataset, or your access changed. Preview the plan again.';
      return;
    }

    busy = true;
    error = null;
    try {
      if (plan.registrationStep === 'create-resource') {
        const draft = resourceDraft({
          title: plan.title,
          license: plan.license || undefined,
          description: plan.description || undefined,
        });
        await createResource(
          resourceCreate(plan.resourceId, plan.kind, draft, plan.versionDraft),
          execAccess.beforeSend,
        );
        completedMutations.push(`registered ${plan.kind} ${plan.resourceId} (${plan.version})`);
        catalogRegisteredByRun = true;
        if (!viewAccess.stands()) return;
        await sourceCatalog.changed();
        if (!viewAccess.stands()) return;
      } else if (plan.registrationStep === 'add-version') {
        await addVersion(plan.resourceId, plan.versionBody, execAccess.beforeSend);
        completedMutations.push(`added version ${plan.version} to ${plan.resourceId}`);
        catalogRegisteredByRun = true;
        if (!viewAccess.stands()) return;
        await sourceCatalog.changed();
        if (!viewAccess.stands()) return;
      }

      if (!catalogStillValid()) {
        throw new PreviewDriftError('The catalog state changed from the reviewed preview.');
      }
      if (!datasetStillValid()) {
        throw new PreviewDriftError('The target dataset changed since the dry-run preview.');
      }

      if (plan.mode === 'fetch') {
        const reviewedFiles = plan.files;
        const resourceId = plan.resourceId;
        const versionId = plan.version;
        const task = await startSourceTask(
          [resourceId],
          'fetch',
          async (send) => {
            let liveResource: Resource;
            try {
              ({ resource: liveResource } = await readResource(resourceId, {
                beforeSend: send,
              }));
            } catch (e) {
              if (e instanceof api.ApiError && e.status === 404) {
                send();
                void sourceCatalog.changed();
                throw new PreviewDriftError(
                  'The registered resource no longer exists on the server, so nothing was fetched.',
                );
              }
              throw e;
            }
            send();
            const liveVer = findVersion(liveResource, versionId);
            if (
              !liveVer ||
              liveVer.retired ||
              !allowsVersion(liveResource, liveVer, 'fetch') ||
              !distributionsPinned(liveVer.distributions ?? []) ||
              !filesMatch(reviewedFiles, registeredFilesFor(liveResource.id, liveVer, 'fetch', ''))
            ) {
              void sourceCatalog.changed();
              throw new PreviewDriftError(
                'The registered version changed on the server and no longer matches the reviewed preview, so nothing was fetched.',
              );
            }
            return fetchVersion(resourceId, versionId, send);
          },
          undefined,
          execAccess.beforeSend,
        );
        if (viewAccess.stands()) {
          onstarted?.(task);
          onclose();
        }
        return;
      }

      const ds = plan.dataset;
      let loadIfMatch = plan.ifMatch;
      if (plan.createDataset) {
        const made = await api.createDataset(
          ds,
          'persistent',
          {},
          {
            onUnauthorized: sourceUnauthorized(),
            beforeSend: execAccess.beforeSend,
          },
        );
        completedMutations.push(`created dataset ${ds}`);
        creatingDatasetNow = true;
        dataset = ds;
        createDataset = false;
        if (!viewAccess.stands()) return;
        await app.refreshDatasets();
        if (!viewAccess.stands()) return;
        const listed = app.datasets.find((d) => d.name === ds);
        const createdStay = app.datasetStay(ds);
        const createdId = typeof made.id === 'string' && made.id.length > 0 ? made.id : null;
        if (!listed || createdStay === null || !createdId || listed.id !== createdId) {
          creatingDatasetNow = false;
          throw new PreviewDriftError(
            `The identity of the newly created dataset ${ds} could not be confirmed.`,
          );
        }
        targetStay = createdStay;
        targetDatasetId = createdId;
        datasetCreatedByRun = true;
        creatingDatasetNow = false;
        if (!catalogStillValid()) {
          throw new PreviewDriftError(
            `Your access or catalog state for ${plan.resourceId} changed, so nothing was loaded.`,
          );
        }
        if (made.head !== undefined) {
          assertFreshDatasetHead(ds, made.head);
          if (listed.head !== undefined) assertFreshDatasetHead(ds, listed.head);
          loadIfMatch = revisionTag({
            datasetId: createdId,
            branchId: createdId,
            commit: 0,
          });
        } else {
          if (listed.head !== undefined) assertFreshDatasetHead(ds, listed.head);
          const branches = await api.branches(
            ds,
            undefined,
            undefined,
            execAccess.beforeSend,
            sourceUnauthorized(),
          );
          if (!viewAccess.stands()) return;
          if (branches.datasetId !== createdId) {
            throw new PreviewDriftError(
              `The identity of the newly created dataset ${ds} changed before loading, so nothing was loaded.`,
            );
          }
          const mains = branches.branches.filter((b) => b.name === 'main');
          const main = mains.length === 1 ? mains[0] : undefined;
          if (
            !main ||
            main.id !== createdId ||
            (main.broken !== undefined && main.broken !== false)
          ) {
            throw new PreviewDriftError(
              `Could not determine the initial revision of newly created dataset ${ds}, so nothing was loaded.`,
            );
          }
          assertFreshDatasetHead(ds, main.head);
          loadIfMatch = revisionTag({
            datasetId: createdId,
            branchId: main.id,
            commit: 0,
          });
        }
      }

      if (!loadIfMatch) {
        throw new PreviewDriftError(
          'The reviewed dataset revision could not be verified, so nothing was loaded.',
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
      const reviewedFiles = plan.files;
      const pinnedIfMatch = loadIfMatch;
      const task = await startSourceTask(
        [plan.resourceId],
        'load',
        async (send) => {
          let livePlan: SourceLoadPlan;
          try {
            livePlan = await planLoad(recipe, send);
          } catch (e) {
            if (e instanceof api.ApiError && e.status === 404) {
              send();
              void sourceCatalog.changed();
              throw new PreviewDriftError(
                'The registered resource or version no longer exists on the server, so nothing was loaded.',
              );
            }
            throw e;
          }
          send();
          if (!filesMatch(reviewedFiles, livePlan.files)) {
            void sourceCatalog.changed();
            throw new PreviewDriftError(
              'The resolved files no longer match the reviewed preview, so nothing was loaded.',
            );
          }
          return loadRecipe(ds, recipe, pinnedIfMatch, send);
        },
        sourceTarget(ds, 'load', targetStay, targetDatasetId),
        execAccess.beforeSend,
      );
      if (viewAccess.stands()) {
        onstarted?.(task);
        onclose();
      }
    } catch (e) {
      if (!viewAccess.stands()) return;
      sourceCatalog.noteFailure(e);
      const reason = sourceError(e);
      if (completedMutations.length > 0) {
        previewData = null;
        confirmed = false;
        error = `Partially completed (${completedMutations.join('; ')}), but the remaining step failed: ${reason} Run a fresh preview before retrying.`;
      } else if (e instanceof PreviewDriftError) {
        previewData = null;
        confirmed = false;
        error = `${reason} Run a fresh preview before retrying.`;
      } else {
        if (
          (e instanceof api.ApiError && (e.status === 412 || e.status === 409)) ||
          !allowedToRun(plan)
        ) {
          if (e instanceof api.ApiError && e.status === 409) void sourceCatalog.changed();
          previewData = null;
          confirmed = false;
        }
        error = reason;
      }
    } finally {
      busy = false;
    }
  }

  $effect(() => {
    if (!previewData || busy || allowedToRun(previewData)) return;
    previewData = null;
    confirmed = false;
    error = 'The catalog, dataset, or your access changed. Preview the plan again.';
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
        {#if registry}From <strong>{registry}</strong>.
        {/if}{#if missingDigests && registrationStep !== 'reuse-version'}
          Review the catalog metadata. A dry-run preview registers and loads nothing, but this entry
          has no checksum, and <strong>Fetch &amp; pin checksum</strong> registers the version immediately,
          before its files are downloaded.
        {:else}
          Review the catalog metadata and run a dry-run preview before any resource is registered or
          loaded.
        {/if}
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
        <span class="small muted">
          {registrationStep === 'reuse-version' ? 'Registered distributions' : 'Distributions'} ({fmtCount(
            effectiveDistributions.length,
            'file',
          )})
        </span>
        <ul>
          {#each effectiveDistributions as d, i (i)}
            <li>
              <span class="mono wrap">{d.url}</span>
              <div class="row-inline">
                <span class="badge">{distributionFormatLabel(d)}</span>
                {#if d.byteSize != null}
                  <span class="faint small">{fmtBytes(d.byteSize)}</span>
                {:else if probed[d.url]?.byteSize != null}
                  <span class="faint small" title="The size that the origin states"
                    >about {fmtBytes(probed[d.url].byteSize ?? 0)}</span
                  >
                {:else if probed[d.url]}
                  <span class="faint small" title={probed[d.url].error}
                    >{probed[d.url].error ? 'size check failed' : 'the origin states no size'}</span
                  >
                {/if}
                {#if !isValidSha256(d.sha256)}
                  <span class="badge warn">no SHA-256</span>
                {/if}
              </div>
            </li>
          {/each}
        </ul>
        {#if unsized.length}
          <button type="button" class="btn sm" disabled={probing} onclick={() => void checkSizes()}>
            {probing ? 'Asking the origin…' : 'Check size'}
          </button>
        {/if}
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
              {#if f.byteSize != null}<span>{fmtBytes(f.byteSize)}</span>{/if}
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

  {#if !previewData && pinning && pinTask}
    <p class="small muted" role="status">
      <span class="spinner" aria-hidden="true"></span>
      Downloading to compute the checksum. {transferText(pinTask) ?? ''}
    </p>
  {:else if !previewData && formProblem}
    <div id="harvest-form-problem" class="validation-box" role="alert">
      <span>{formProblem}</span>
      {#if missingDigests && !registrationProblem}
        <p class="small muted">
          {#if registrationStep !== 'reuse-version'}
            Fetch &amp; pin registers this version immediately, without a dry-run preview. If the
            download fails or is cancelled, the version stays registered without a checksum and
            cannot be loaded until its files are pinned.
          {/if}
          The server downloads the files over HTTPS and records the SHA-256 digests that it computes.
          Every later load is verified against them. They do not prove that this first copy is the publisher's.
        </p>
        <button
          type="button"
          class="btn sm primary"
          onclick={() => void fetchAndPin()}
          disabled={busy}
        >
          {#if busy}<span class="spinner" aria-hidden="true"></span>{/if}
          Fetch &amp; pin checksum
        </button>
      {/if}
      {#if missingDigests && onregister && (existing ? allows(existing, 'add-version') : scopes.length > 0)}
        <button
          type="button"
          class="btn sm"
          onclick={() => {
            const target: HarvestCandidate = {
              ...candidate,
              id: id.trim() || candidate.id,
              title: title.trim() || candidate.title,
              version: version.trim() || candidate.version,
              distributions: effectiveDistributions.map((d) => ({ ...d })),
            };
            onclose();
            onregister(target);
          }}
          disabled={busy}
        >
          Register with checksums…
        </button>
      {/if}
    </div>
  {/if}
  {#if pinFailure}
    <div class="error-box" role="alert" data-testid="pin-failure">
      {pinFailure}
      {#if existingVersion}
        <span class="mono">{id}</span> version <span class="mono">{version}</span> is registered in the
        catalog without a checksum. Fetch &amp; pin again, or remove the version on its page.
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
        disabled={busy || pinning || !!formProblem}
        aria-describedby={formProblem ? 'harvest-form-problem' : undefined}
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
  .validation-box {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--sp-2);
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid var(--warn);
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
