<script lang="ts">
  import { deploymentPath } from '$lib/deployment';
  import LoadFiles from '$components/LoadFiles.svelte';
  import TableSample from '$components/TableSample.svelte';
  import { headUrl } from '$lib/skos';
  function importTarget(el: HTMLElement) {
    if (page.url.hash === '#upload' || location.hash === '#upload') {
      el.scrollIntoView();
      el.focus({ preventScroll: true });
    }
  }
  import ValidationQueue from '$components/ValidationQueue.svelte';
  import ValidationTraceStrip from '$components/ValidationTraceStrip.svelte';
  import { findingText } from '$lib/validation-queue';
  import ReportHistory from '$components/ReportHistory.svelte';
  import { type ValidationRun, sameInputs, downloadValidation } from '$lib/validation-queue';
  import PageActions from '$components/PageActions.svelte';
  import PanelBoundary from '$components/PanelBoundary.svelte';
  import * as Tabs from '$components/ui/tabs';
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { tick, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { branchOption, branchParam, MAIN, onBranch, splitTarget } from '$lib/branches';
  import { commitParent } from '$lib/commits';
  import { diffGraphHref } from '$lib/diff-graph';
  import { matchesRevision, normalizeAt, validAt } from '$lib/history';
  import { formatEditor } from '$lib/fmt-edit';
  import { formatAny, lintAny } from '$lib/fmt-wasm';
  import { lintCounts, lintSummary } from '$lib/lint-view';
  import { lintRunner } from '$lib/lint-runner';
  import { formatFailure } from '$lib/fmt-view';
  import { compactionSummary, lastCompaction } from '$lib/compaction';
  import { fmtBytes, fmtCompact, fmtCount, fmtInt, fmtMs, fmtRelative, fmtTime } from '$lib/format';
  import { displayIri, localName, WELL_KNOWN } from '$lib/rdf';
  import {
    DEFAULT_SHACLC,
    readShaclSyntax,
    shaclSyntaxKey,
    shaclTraceAbsence,
    shapesFormatLanguage,
    shapesLintRequest,
    shapesLabel,
    shapesPrefixes,
    type ShaclSyntax,
  } from '$lib/shacl';
  import { readLang, validateLangKey, type ValidateLang } from '$lib/shex';
  import { load, save } from '$lib/storage';
  import { routes } from '$lib/routes';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { useCommands, useProvider } from '$lib/launcher.svelte';
  import { branchProvider } from '$lib/palette.svelte';
  import { cloneDetail, cloneResultText, originSummary } from '$lib/clone';
  import { followTasks, taskFeed, taskMatchesDatasetTarget } from '$lib/tasks.svelte';
  import {
    batchProblem,
    patchProblem,
    snapshotUpload,
    tableKind,
    tableProblem,
    uploadInput,
    uploadRevision,
    type UploadDestination,
    type UploadRevision,
    uploadSessionKey,
    UPLOAD_ACCEPT,
    type UploadStage,
  } from '$lib/upload';
  import type { Revision } from '$lib/reviewed-revision';
  import { previewUpload } from '$lib/write-preview';
  import { useUploadDrafts, type UploadDraft } from '$lib/upload-drafts.svelte';
  import BackupsPanel from '$components/BackupsPanel.svelte';
  import BranchesPanel from '$components/BranchesPanel.svelte';
  import CommunitiesPanel from '$components/CommunitiesPanel.svelte';
  import StatChips from '$components/StatChips.svelte';
  import ReviewedWrite from '$components/ReviewedWrite.svelte';
  import CloneDialog from '$components/CloneDialog.svelte';
  import SourceWithdrawalExplorer from '$components/SourceWithdrawalExplorer.svelte';
  import type { WithdrawalTarget } from '$lib/source-withdrawal';
  import DatasetDialogs from '$components/DatasetDialogs.svelte';
  import DatasetSettingsTab from '$components/DatasetSettingsTab.svelte';
  import DescribePanel from '$components/DescribePanel.svelte';
  import FullTextPanel from '$components/FullTextPanel.svelte';
  import HistoryPanel from '$components/HistoryPanel.svelte';
  import IngestPanel from '$components/IngestPanel.svelte';
  import SnapshotsPanel from '$components/SnapshotsPanel.svelte';
  import Icon from '$components/Icon.svelte';
  import QualityCard from '$components/QualityCard.svelte';
  import ReviewBadge from '$components/ReviewBadge.svelte';
  import { reviewCounts } from '$lib/review-count.svelte';
  import DatasetOperations from '$components/DatasetOperations.svelte';
  import ReasoningPanel from '$components/ReasoningPanel.svelte';
  import ShexPanel from '$components/ShexPanel.svelte';
  import SpatialIndexPanel from '$components/SpatialIndexPanel.svelte';
  import DatasetSources from '$components/sources/DatasetSources.svelte';
  import TaskList from '$components/TaskList.svelte';
  import TermView from '$components/TermView.svelte';
  import TurtleEditor from '$components/TurtleEditor.svelte';
  import VectorIndexPanel from '$components/VectorIndexPanel.svelte';
  import WriteValidationPanel from '$components/WriteValidationPanel.svelte';

  const name = $derived(page.params.name ?? '');
  // the top bar's dataset follows the page's, as on every page that names one
  $effect(() => {
    if (name && name !== app.current && app.datasets.some((d) => d.name === name))
      app.setDataset(name);
  });
  const info = $derived(app.datasets.find((d) => d.name === name));
  /** The branch the page shows (`?branch=`): null for `main`. */
  const branch = $derived(branchParam(page.url.searchParams.get('branch')));
  /** The dataset on that branch, as the API client takes it (`name@branch`). */
  const target = $derived(onBranch(name, branch));
  const prefixes = $derived(app.prefixes(target));

  type Tab =
    | 'overview'
    | 'data'
    | 'schema'
    | 'views'
    | 'ops'
    | 'sources'
    | 'communities'
    | 'settings';
  const STATS_TABS = new Set<Tab>(['overview', 'data', 'schema', 'views', 'ops']);
  const tab = $derived<Tab>(
    ((t, hash, commitParam, taskParam) => {
      if (hash === '#upload' || hash === '#history') return 'data';
      if (hash === '#validate') return 'schema';
      if (hash === '#tasks') return 'ops';
      if (
        t === 'overview' ||
        t === 'data' ||
        t === 'schema' ||
        t === 'views' ||
        t === 'ops' ||
        t === 'communities' ||
        t === 'settings'
      )
        return t;
      // a caller without the catalog gets no hint that the tab exists
      if (t === 'sources' && sourceCatalog.visible) return 'sources';
      if (taskParam) return 'ops';
      if (/^\d{1,15}$/.test(commitParam ?? '')) return 'data';
      return 'overview';
    })(
      page.url.searchParams.get('tab'),
      page.url.hash,
      page.url.searchParams.get('commit'),
      page.url.searchParams.get('task'),
    ),
  );
  const isStatsTab = $derived(STATS_TABS.has(tab));

  // Every dataset can offer branches; older servers may answer 404 or 501.
  let branchList = $state<api.Branch[] | null>(null);
  const branchSession = $derived(uploadSessionKey(auth.who));
  // A return to the same selection starts a new visit, even in the same page component.
  const branchVisit = $derived({ name, branch, tab, session: branchSession });
  let branchRequest = 0;
  let uploadMetadata = $state.raw<{
    visit: typeof branchVisit;
    destination: UploadDestination;
  } | null>(null);
  let branchesError = $state<api.ApiError | Error | null>(null);
  let branchesLoading = $state(false);
  const inMemory = $derived(info?.type === 'mem');
  const hasBranches = $derived(branchList != null);
  /** Servers without branch support answer 404 or 501. */
  const branchesUnsupported = $derived(
    branchesError instanceof api.ApiError &&
      (branchesError.status === 404 || branchesError.status === 501),
  );
  /** The branch the page shows, once the list has it. */
  const shown = $derived(branchList?.find((b) => b.name === (branch ?? MAIN)));

  async function loadBranches() {
    const visit = branchVisit;
    const ds = visit.name;
    const request = ++branchRequest;
    const current = () => request === branchRequest && visit === branchVisit;
    branchesLoading = true;
    uploadMetadata = null;
    try {
      let list: api.BranchList;
      try {
        list = await api.branches(ds);
        if (!current()) return;
        if (
          !Array.isArray(list?.branches) ||
          list.branches.some((b) => typeof b?.name !== 'string') ||
          new Set(list.branches.map((b) => b.name)).size !== list.branches.length
        )
          throw new Error('The server returned an invalid branch list.');
        branchList = list.branches;
        branchesError = null;
      } catch (error) {
        if (!current()) return;
        // Keep navigation available during an outage. Only a fresh lookup can verify uploads.
        if (error instanceof api.ApiError && (error.status < 500 || error.status === 501))
          branchList = null;
        branchesError = error as Error;
        if (
          visit.tab !== 'data' ||
          visit.branch ||
          !branchesUnsupported ||
          uploads().hasIdentifiedDraft(ds)
        )
          return;
        // Only a legacy main without identity metadata can opt out of a branch condition.
        try {
          const dataset = await api.getDataset(ds);
          if (current() && dataset?.name === ds && !('id' in dataset))
            uploadMetadata = { visit, destination: 'unreviewed' };
        } catch {
          // An inaccessible dataset cannot establish a legacy destination.
        }
        return;
      }

      if (visit.tab !== 'data') return;
      const destination = uploadRevision(onBranch(ds, visit.branch), list);
      if (destination) uploadMetadata = { visit, destination };
    } finally {
      if (current()) branchesLoading = false;
    }
  }

  $effect(() => {
    // Branch choices belong to the whole dataset and stay usable during a branch switch.
    void name;
    void branchSession;
    branchList = null;
    branchesError = null;
  });

  $effect(() => {
    if (branchVisit.name && auth.loaded) untrack(loadBranches);
  });

  /** The page's URL with these query parameters changed (null removes one). */
  function withParams(changes: Record<string, string | null>, hash = '') {
    const p = new URLSearchParams(page.url.search);
    for (const [k, v] of Object.entries(changes)) {
      if (v == null) p.delete(k);
      else p.set(k, v);
    }
    const qs = p.toString();
    return `${resolve('/datasets/[name]', { name })}${qs ? `?${qs}` : ''}${hash}`;
  }

  /** Show another branch. The choice lives in the URL, so a link opens the same branch. */
  function selectBranch(b: string) {
    const hash = page.url.hash;
    const keepTab = !hash && tab !== 'overview' ? tab : page.url.searchParams.get('tab');
    goto(
      withParams(
        {
          branch: b === MAIN ? null : b,
          tab: keepTab && keepTab !== 'overview' ? keepTab : null,
          at: null,
          commit: null,
          task: null,
        },
        hash,
      ),
      { reset: false },
    );
  }

  // the open items of the memory review inbox, for a caller who may review them
  const review = $derived(reviewCounts.of(name));
  $effect(() => {
    void refreshKick;
    void reviewCounts.refresh(name);
  });

  const TABS = $derived<{ id: Tab; label: string; icon: string }[]>([
    { id: 'overview', label: 'Overview', icon: 'database' },
    { id: 'data', label: 'Data & Branches', icon: 'branch' },
    { id: 'schema', label: 'Schema & Validation', icon: 'check' },
    { id: 'views', label: 'Reasoning & Views', icon: 'wand' },
    { id: 'ops', label: 'Governance & Operations', icon: 'archive' },
    ...(sourceCatalog.visible
      ? [{ id: 'sources' as const, label: 'Sources', icon: 'download' }]
      : []),
    { id: 'communities', label: 'Communities', icon: 'layers' },
    { id: 'settings', label: 'Settings', icon: 'sliders' },
  ]);
  function setTab(t: Tab) {
    goto(
      withParams({
        tab: t === 'overview' ? null : t,
        ...(STATS_TABS.has(t) ? {} : { at: null }),
        commit: null,
        task: null,
      }),
      {
        // a tab is a step that Back returns to (ROADMAP item 633)
        reset: false,
      },
    );
  }
  // the command palette (ROADMAP item 631): the tabs and the branches
  useCommands(() =>
    TABS.map((t) => ({
      id: `dataset.tab.${t.id}`,
      label: `Show ${t.label.toLowerCase()}`,
      icon: t.icon,
      keywords: [t.label],
      active: () => tab !== t.id,
      run: () => setTab(t.id),
    })),
  );
  useProvider(
    branchProvider({
      list: () => (branchList ?? []).map((b) => b.name),
      current: () => branch ?? MAIN,
      choose: selectBranch,
    }),
  );

  let stats = $state<api.DatasetStats | null>(null);
  let statsError = $state<api.ApiError | Error | null>(null);
  /** The state the figures describe (`at=`): empty for the head. */
  const requestedAt = $derived(isStatsTab ? (page.url.searchParams.get('at') ?? '') : '');
  const revision = $derived(validAt(requestedAt) ? (normalizeAt(requestedAt) ?? '') : requestedAt);
  const statsScope = $derived({ target, revision, session: branchSession });
  const readAt = $derived(revision && stats?.commit != null ? `commit:${stats.commit}` : revision);
  let statsRequest = 0;
  let statsAt = $state('');
  const statsAtOk = $derived(validAt(statsAt));
  let loading = $state(false);
  let taskKick = $state(0);
  /** Bumped after anything that may have changed the dataset (panels reload). */
  let refreshKick = $state(0);
  /** Bumped when the write-time guard changes. */
  let validationKick = $state(0);
  /** `?commit=`: the commit whose changes the History panel opens. */
  const linkedCommit = $derived.by(() => {
    const c = page.url.searchParams.get('commit') ?? '';
    return /^\d{1,15}$/.test(c) ? Number(c) : null;
  });
  let deleteTarget = $state<string | null>(null);
  let cloneOpen = $state(false);
  /** The last clone of this dataset that finished, for an "Open" link. */
  let cloned = $state<string | null>(null);
  /** How that clone was made and the job records it took (from its task's detail), when the server says. */
  let clonedHow = $state<string | null>(null);
  $effect(() => {
    void name;
    cloned = null;
    clonedHow = null;
  });

  async function loadStats() {
    const scope = statsScope;
    const request = ++statsRequest;
    const current = () => request === statsRequest && scope === statsScope;
    loading = true;
    try {
      const at = normalizeAt(scope.revision) ?? undefined;
      const result = await api.datasetStats(scope.target, at);
      if (!current()) return;
      if (
        at &&
        (!matchesRevision(at, result.at) ||
          result.commit == null ||
          (at.startsWith('commit:') && Number(at.slice(7)) !== result.commit))
      )
        throw new Error('The server did not confirm the requested revision.');
      stats = result;
      statsError = null;
    } catch (e) {
      if (current()) statsError = e as Error;
    } finally {
      if (current()) loading = false;
    }
  }

  function showStats(value: string) {
    if (!validAt(value)) return;
    const at = normalizeAt(value) ?? '';
    if (at === revision) void loadStats();
    else
      void goto(
        withParams(
          {
            at: at || null,
            tab: tab === 'overview' ? null : tab,
            commit: null,
            task: null,
          },
          page.url.hash,
        ),
        { reset: false },
      );
  }

  // Only a new target or revision resets the page. Reloading the prefixes must
  // not unmount the panels and their open dialogs
  $effect(() => {
    if (!name) return;
    const { target: ds, revision: at } = statsScope;
    untrack(() => {
      stats = null;
      statsError = null;
      statsAt = at;
      void app.loadPrefixes(ds);
      void loadStats();
    });
  });

  function handleTaskDone(t: api.Task) {
    if (t.state === 'failed') toasts.push('error', `${t.kind} failed`, t.message);
    else if (t.state === 'cancelled') toasts.push('info', `${t.kind} cancelled`, t.message);
    else if (t.kind === 'clone' && t.target) {
      const d = cloneDetail(t);
      clonedHow = d ? cloneResultText(d) : null;
      toasts.push(
        'success',
        `Cloned into /${t.target}`,
        [t.message, clonedHow].filter(Boolean).join('; '),
      );
      cloned = t.target;
    } else if (t.kind === 'text-rebuild')
      toasts.push('success', 'Full-text index built', t.message);
    else if (t.kind === 'geo-index') toasts.push('success', 'Spatial index built', t.message);
    else if (t.kind === 'vector-index') toasts.push('success', 'Vector index built', t.message);
    else toasts.push('success', `${t.kind} finished`, t.message);
    refreshAll();
  }

  // Keep task-completion notifications and immediate refreshes active across all tabs
  // (e.g. Clone/Compact from Overview or index rebuilds from Views).
  let lastTaskKick = untrack(() => taskKick);
  $effect(() => {
    if (taskKick === lastTaskKick) return;
    lastTaskKick = taskKick;
    void taskFeed.refresh();
  });

  $effect(() => {
    const ds = name;
    const scoped = target;
    if (!ds) return;
    return untrack(() => followTasks(handleTaskDone, (t) => taskMatchesDatasetTarget(t, scoped)));
  });

  function refreshAll() {
    refreshKick++;
    void loadStats();
    void loadBranches();
    void app.refreshDatasets();
    void app.loadPrefixes(target, true);
  }

  // --- actions -----------------------------------------------------------
  let acting = $state<string | null>(null);

  async function startTask(label: string, fn: (beforeSend: () => void) => Promise<api.Task>) {
    const visit = branchVisit;
    const lease = auth.lease(name, 'admin', () => visit === branchVisit);
    if (!lease) return;
    acting = label;
    try {
      const t = await fn(lease.beforeSend);
      if (lease.mine()) toasts.push('info', `${label} started`, t?.id ? `Task ${t.id}` : undefined);
      taskKick++;
    } catch (e) {
      if (lease.mine()) toasts.error(`${label} failed`, e);
    } finally {
      acting = null;
    }
  }

  /** Turn the dataset's automatic compaction off or on, keeping its other settings. */
  async function toggleAutoCompaction(c: api.CompactionStatus) {
    acting = 'Automatic compaction';
    try {
      await api.setCompaction(target, { ...c.own, enabled: !c.policy.enabled });
      await loadStats();
    } catch (e) {
      toasts.error('Changing automatic compaction failed', e);
    } finally {
      acting = null;
    }
  }

  // read-only servers disable the write actions
  let readOnly = $state(false);
  $effect(() => {
    api.cachedServerInfo().then(
      (s) => (readOnly = s?.readOnly === true),
      () => {},
    );
  });

  const uploads = useUploadDrafts();
  const canUpload = $derived(auth.can(name, 'write'));
  /** The graph whose withdrawal is previewed, with the dataset target it belongs to. */
  let withdrawal = $state.raw<{ ds: string; target: WithdrawalTarget } | null>(null);
  const uploadIdentity = $derived(
    uploadMetadata?.visit === branchVisit ? uploadMetadata.destination : null,
  );
  const activeTransfer = $derived(uploads().activeTransfer(target));
  const uploadDraft = $derived(uploadIdentity && uploads().get(target, uploadIdentity));
  const previousUpload = $derived(uploads().previous(target, uploadDraft));
  $effect(() => {
    const drafts = uploads();
    const ds = target;
    const identity = uploadIdentity;
    // Recreate an empty draft if this document returns from the back/forward cache.
    void uploadDraft;
    if (ds && identity) untrack(() => drafts.ensure(ds, identity));
  });
  $effect(() => {
    const draft = uploadDraft;
    if (draft?.outcome?.kind === 'accepted' && draft.needsRefresh) {
      draft.needsRefresh = false;
      untrack(refreshAll);
    }
  });

  let fileInput: HTMLInputElement | undefined = $state();
  let mappingInput: HTMLInputElement | undefined = $state();
  let uploadSubmit: HTMLButtonElement | undefined = $state();
  let reviewHistory: HTMLAnchorElement | undefined = $state();

  function addFiles(draft: UploadDraft, list: FileList | null | undefined) {
    if (draft === uploadDraft && list?.length) uploads().addFiles(draft, list);
  }

  function setFileDecision(
    draft: UploadDraft,
    id: number,
    decision: 'keep' | 'skip',
    button: HTMLButtonElement,
  ) {
    if (draft !== uploadDraft || draft.stage) return;
    draft.queue = draft.queue.map((entry) => (entry.id === id ? { ...entry, decision } : entry));
    button.closest('li')?.querySelector<HTMLButtonElement>('.file-details button')?.focus();
  }

  async function acknowledgeUpload(draft: UploadDraft) {
    if (draft !== uploadDraft) return;
    draft.retryAcknowledged = true;
    await tick();
    if (draft !== uploadDraft) return;
    const next = uploadSubmit && !uploadSubmit.disabled ? uploadSubmit : reviewHistory;
    next?.focus();
  }

  let uploadPreview = $state.raw<{ draft: UploadDraft; opener: HTMLElement } | null>(null);
  $effect(() => {
    // leaving the destination, or a refresh that finds another one, ends its preview
    if (uploadPreview && uploadIdentity && uploadPreview.draft !== uploadDraft)
      uploadPreview = null;
    if (uploadPreview && uploadPreview.draft.target !== target) uploadPreview = null;
  });

  /** The head of the draft's own branch now, which the preview puts under review. */
  async function reviewUpload(draft: UploadDraft, signal: AbortSignal) {
    const now = uploadRevision(
      draft.target,
      await api.branches(splitTarget(draft.target).name, signal),
    );
    if (!now || uploads().get(draft.target, now) !== draft)
      throw new api.ApiError(412, 'The upload destination was replaced.');
    if (!now.supported) throw new Error('This server does not support upload previews.');
    return { datasetId: now.datasetId, branchId: now.branchId, commit: now.head };
  }

  /** Why the draft cannot be previewed or sent now, whatever the drawer has shown. */
  function uploadProblem(draft: UploadDraft) {
    if (draft.pendingDecisions) return 'Decide whether to keep the files that may be duplicates.';
    if (draft.blocked) return 'Check the result of the last upload before sending another one.';
    if (activeTransfer) return 'Another upload is in progress.';
    if (!uploadIdentity) return 'The upload destination is being checked.';
    return batchProblem(draft, uploadIdentity);
  }

  const reviewedUpload = (r: Revision): UploadRevision => ({
    datasetId: r.datasetId,
    branchId: r.branchId,
    head: r.commit,
    supported: true,
  });

  function commitUpload(draft: UploadDraft, revision: Revision) {
    uploadPreview = null;
    if (draft !== uploadDraft || readOnly) return;
    draft.reviewedHead = revision.commit;
    void uploads().submit(draft, reviewedUpload(revision));
  }

  function uploadStatus(stage: UploadStage) {
    switch (stage.kind) {
      case 'indeterminate':
        return 'Upload in progress…';
      case 'sending':
        return `Sending ${stage.percent}%`;
      case 'waiting':
        return 'Waiting for the server to finish…';
      case 'loading':
        // The progress bar carries the numbers, which would be announced every second here.
        return 'The server is loading the data…';
    }
  }

  /** `42% · indexing · 1.2M quads · ~14s remaining` */
  const loadText = (stage: Extract<UploadStage, { kind: 'loading' }>) =>
    [`${stage.percent}%`, stage.detail].filter(Boolean).join(' · ');

  // result cache
  let clearingCache = $state(false);
  async function clearCache() {
    clearingCache = true;
    try {
      const r = await api.clearResultCache(target);
      toasts.push(
        'success',
        'Result cache cleared',
        r ? `${fmtInt(r.cleared)} entries, ${fmtBytes(r.bytes)}` : undefined,
      );
      void loadStats();
    } catch (e) {
      toasts.error('Could not clear the result cache', e);
    } finally {
      clearingCache = false;
    }
  }

  // `#validate`, `#history`, and `#tasks` scroll to their panels once statistics mount them
  let validateSection = $state<HTMLElement>();
  $effect(() => {
    if (validateSection && page.url.hash === '#validate')
      validateSection.scrollIntoView({ block: 'start' });
  });
  let historySection = $state<HTMLElement>();
  $effect(() => {
    if (historySection && page.url.hash === '#history')
      historySection.scrollIntoView({ block: 'start' });
  });
  let tasksSection = $state<HTMLElement>();
  $effect(() => {
    if (tasksSection && page.url.hash === '#tasks') tasksSection.scrollIntoView({ block: 'start' });
  });

  // the Validate panel's language, per dataset (ShEx only where the server offers it)
  let validateLang = $state<ValidateLang>('shacl');
  let shexConforms = $state<boolean | null>(null);
  $effect(() => {
    validateLang = readLang(load<unknown>(validateLangKey(name), null));
  });
  const lang = $derived<ValidateLang>(info?.endpoints?.shex ? validateLang : 'shacl');
  function setLang(l: ValidateLang) {
    validateLang = l;
    save(validateLangKey(name), l);
  }

  // SHACL validation
  const DEFAULT_SHAPES = `@prefix sh:   <http://www.w3.org/ns/shacl#> .
@prefix xsd:  <http://www.w3.org/2001/XMLSchema#> .
@prefix foaf: <http://xmlns.com/foaf/0.1/> .
@prefix ex:   <http://example.org/> .

# Every ex:Person (subclasses included) has exactly one string name
# and exactly one integer age between 0 and 150.
ex:PersonShape a sh:NodeShape ;
  sh:targetClass ex:Person ;
  sh:property [
    sh:path foaf:name ;
    sh:minCount 1 ; sh:maxCount 1 ;
    sh:datatype xsd:string ;
  ] ;
  sh:property [
    sh:path foaf:age ;
    sh:minCount 1 ; sh:maxCount 1 ;
    sh:datatype xsd:integer ;
    sh:minInclusive 0 ; sh:maxInclusive 150 ;
  ] .`;
  const shapesKey = $derived(`sparkles.shacl.${name}`);
  let shapes = $state(DEFAULT_SHAPES);
  // the shapes editor's syntax: Turtle or SHACLC (per dataset)
  let shapesSyntax = $state<ShaclSyntax>('turtle');
  let shaclGraph = $state('default');
  let useInferences = $state(true);
  let validating = $state(false);
  let downloadingReport = $state(false);
  let historyRuns = $state.raw<ValidationRun<api.ShaclReport>[]>([]);
  let selectedRun = $state(0);
  const savedRun = $derived(historyRuns[selectedRun]);
  const report = $derived(savedRun?.report);
  const currentInputs = () => ({ target, shapes, options: shaclOpts() });
  const matches = $derived(!!savedRun && sameInputs(savedRun, currentInputs()));
  $effect(() => {
    void target;
    historyRuns = [];
    selectedRun = 0;
    validating = false;
    shaclError = null;
    return () => {
      shaclCtl?.abort();
      shaclCtl = null;
    };
  });
  let shaclError = $state<string | null>(null);

  let shaclCtl: AbortController | null = null;

  $effect(() => {
    // per-dataset shapes draft
    shapesSyntax = readShaclSyntax(load<unknown>(shaclSyntaxKey(name), null));
    shapes = load(shapesKey, shapesSyntax === 'shaclc' ? DEFAULT_SHACLC : DEFAULT_SHAPES);
    shaclGraph = 'default';
    shaclError = null;
  });

  // dataset prefixes plus those declared in the shapes graph, for the results table
  const reportPrefixes = $derived.by(() => {
    const p: Record<string, string> = { ...prefixes };
    for (const [k, ns] of Object.entries(
      shapesPrefixes(savedRun?.shapes ?? shapes, savedRun?.options.syntax ?? shapesSyntax),
    ))
      p[k] ??= ns;
    return p;
  });
  // Focus nodes: prefixed name if possible, else namespace + rest (e.g. "ex:person/7"),
  // so the distinguishing tail of the IRI stays visible in a narrow column.
  const nsList = $derived(
    Object.entries(reportPrefixes)
      .filter(([, ns]) => ns)
      .sort((a, b) => b[1].length - a[1].length),
  );
  function focusLabel(iri: string): string {
    const short = displayIri(iri, reportPrefixes);
    if (short !== iri) return short;
    const hit = nsList.find(([, ns]) => iri.startsWith(ns) && iri.length > ns.length);
    return hit ? `${hit[0]}:${iri.slice(hit[1].length)}` : iri;
  }
  const namedGraphs = $derived(
    (stats?.graphs ?? []).flatMap((g) => (g.name == null ? [] : [g.name])),
  );
  const shaclOpts = () => ({
    graph: shaclGraph,
    reasoning: info?.reasoning ? useInferences : undefined,
    syntax: shapesSyntax,
  });

  /** Switch the editor's syntax; an untouched example becomes the other syntax's example. */
  function setShapesSyntax(s: ShaclSyntax) {
    const untouched = !shapes.trim() || shapes === DEFAULT_SHAPES || shapes === DEFAULT_SHACLC;
    shapesSyntax = s;
    save(shaclSyntaxKey(name), s);
    if (untouched) shapes = s === 'shaclc' ? DEFAULT_SHACLC : DEFAULT_SHAPES;
  }

  async function validate() {
    shaclCtl?.abort();
    const request = new AbortController();
    shaclCtl = request;
    validating = true;
    shaclError = null;
    save(shapesKey, shapes);
    const input = currentInputs();
    const started = new Date().toISOString();
    const t0 = performance.now();
    try {
      const result = await api.shacl(input.target, input.shapes, {
        ...input.options,
        signal: request.signal,
      });
      if (request.signal.aborted || target !== input.target) return;
      historyRuns = [
        { ...input, started, elapsed: performance.now() - t0, report: result },
        ...historyRuns.slice(0, 9),
      ];
      selectedRun = 0;
    } catch (e) {
      if (!request.signal.aborted && target === input.target) {
        if (!sameInputs(input, currentInputs()))
          shaclError = 'Validation failed for previous inputs. ' + api.errorMessage(e);
        else shaclError = api.errorMessage(e);
      }
    } finally {
      if (shaclCtl === request) {
        validating = false;
        shaclCtl = null;
      }
    }
  }

  let shapesEditor = $state<TurtleEditor>();
  let formattingShapes = $state(false);

  // lint the shapes a moment after they stop changing, in the browser when the module is
  // there, else through POST /$/lint: the editor's syntax is the linter's language, and the
  // SPARQL of sh:select and the like is linted with it
  let shapesLint = $state<api.LintDiagnostic[]>([]);
  /** the server refused linting (turned off, or not for this caller): stop asking */
  let shapesLintRefused = false;
  const shapesLintCount = $derived(lintCounts(shapesLint));
  const shapesLinter = lintRunner<NonNullable<ReturnType<typeof shapesLintRequest>>>({
    delay: 400,
    run: async (req) => {
      if (shapesLintRefused) return [];
      try {
        return (await lintAny(req)).diagnostics;
      } catch (e) {
        if (e instanceof api.ApiError && [401, 403, 404].includes(e.status))
          shapesLintRefused = true;
        return [];
      }
    },
    show: (found) => {
      shapesLint = found;
      shapesEditor?.setLint(found);
    },
  });

  // every new text, blank or not, starts a new lint and drops the answer of the last one
  $effect(() => {
    if (!shapesEditor) return;
    return shapesLinter.schedule(shapesLintRequest(shapes, shapesSyntax));
  });

  /** Format the shapes graph, in the browser or on the server (Format and Shift+Alt+F). */
  async function formatShapes() {
    const ed = shapesEditor;
    if (!ed || formattingShapes || !ed.snapshot().text.trim()) return;
    // the editor's syntax is the formatter's language
    const language = shapesFormatLanguage(shapesSyntax);
    formattingShapes = true;
    try {
      await formatEditor(ed, (req) => formatAny({ ...req, language }));
      ed.showError(undefined);
    } catch (e) {
      const failure = formatFailure(e, 'these shapes');
      if (!failure) {
        toasts.error('Formatting failed', e);
        return;
      }
      if (failure.line != null) ed.showError(failure.line, failure.column);
      toasts.push('error', failure.title, failure.detail);
    } finally {
      formattingShapes = false;
    }
  }

  async function downloadReport() {
    downloadingReport = true;
    try {
      const submitted = target;
      const blob = await api.shaclRaw(target, shapes, 'text/turtle', shaclOpts());
      downloadValidation(blob, submitted, 'shacl-revalidated.ttl');
    } catch (e) {
      toasts.error('Could not download the report', e);
    } finally {
      downloadingReport = false;
    }
  }

  const SH = WELL_KNOWN.sh;
  const termText = (t: api.Term): string => (t.type === 'triple' ? 'triple term' : t.value);
  const shName = (t: api.Term): string =>
    t.type !== 'uri'
      ? termText(t)
      : t.value.startsWith(SH)
        ? t.value.slice(SH.length)
        : localName(t.value);
  const componentName = (t: api.Term) => shName(t).replace(/ConstraintComponent$/, '');
  const severityClass = (t: api.Term) => {
    const s = shName(t);
    return s === 'Violation' ? 'danger' : s === 'Warning' ? 'warn' : 'iri';
  };
  const severityCounts = $derived.by(() => {
    const m = new Map<string, number>();
    for (const r of report?.results ?? [])
      m.set(shName(r.severity), (m.get(shName(r.severity)) ?? 0) + 1);
    return [...m]
      .map(([k, n]) => `${fmtInt(n)} ${k.toLowerCase()}${n === 1 ? '' : 's'}`)
      .join(', ');
  });

  // --- derived visuals ------------------------------------------------------
  const maxPred = $derived(Math.max(1, ...(stats?.predicates.map((p) => p.count) ?? [1])));
  const maxClass = $derived(Math.max(1, ...(stats?.classes.map((c) => c.instances) ?? [1])));
  const rate = (c: { hits: number; misses: number } | undefined) =>
    c && c.hits + c.misses > 0 ? `${((c.hits / (c.hits + c.misses)) * 100).toFixed(1)}%` : '—';
  const delta = $derived.by(() => {
    if (!stats) return null;
    const total = Math.max(stats.baseQuads + stats.deltaInserts, 1);
    return {
      base: ((stats.baseQuads - stats.deltaDeletes) / total) * 100,
      del: (stats.deltaDeletes / total) * 100,
      ins: (stats.deltaInserts / total) * 100,
      dirty: stats.deltaInserts + stats.deltaDeletes > 0,
    };
  });
  let predShown = $state(15);
  let classShown = $state(15);

  function queryPredicate(iri: string) {
    const q = `SELECT ?s ?o\nWHERE {\n  ?s <${iri}> ?o\n}\nLIMIT 100`;
    openQuery(q);
  }
  function queryClass(iri: string) {
    openQuery(`SELECT ?s\nWHERE {\n  ?s a <${iri}>\n}\nLIMIT 100`);
  }
  /** The query page, on this dataset and branch. */
  function openQuery(query?: string) {
    app.setDataset(name);
    app.queryBranch = branch ?? '';
    app.queryAt = readAt;
    if (query) app.pendingQuery = { query };
    goto(resolve('/query'));
  }
  const explore = (iri: string) =>
    `${resolve('/explore')}?ds=${encodeURIComponent(name)}&iri=${encodeURIComponent(iri)}${branch ? `&branch=${encodeURIComponent(branch)}` : ''}${readAt ? `&at=${encodeURIComponent(readAt)}` : ''}`;
</script>

<svelte:window
  onpageshow={(event) => {
    if (event.persisted) void loadBranches();
  }}
/>

{#snippet transferControls(announce: boolean)}
  {#if activeTransfer}
    {@const { stage, stop } = activeTransfer}
    {#if stage.kind === 'sending' || stage.kind === 'loading'}
      <div
        class="progress"
        role="progressbar"
        aria-label={stage.kind === 'loading' ? 'Load progress' : 'Upload progress'}
        aria-valuenow={stage.percent}
        aria-valuetext={stage.kind === 'loading' ? loadText(stage) : undefined}
      >
        <span style:width="{stage.percent}%"></span>
      </div>
    {/if}
    <div class="row faint">
      <span class="spinner" aria-hidden="true"></span>
      <span role={announce ? 'status' : undefined} aria-hidden={!announce}
        >{uploadStatus(stage)}</span
      >
      {#if stage.kind === 'loading'}
        <span class="mono" aria-hidden="true">{loadText(stage)}</span>
      {/if}
      <span class="spacer"></span>
      <button class="btn sm" onclick={stop}>
        {stage.kind === 'waiting' || stage.kind === 'loading'
          ? 'Stop waiting'
          : stage.kind === 'sending'
            ? 'Stop sending'
            : 'Stop request'}
      </button>
    </div>
    {#if stage.kind === 'loading' && stage.files}<LoadFiles files={stage.files} />{/if}
  {/if}
{/snippet}

{#snippet uploadCheck()}
  <section class="panel">
    <div class="panel-head"><h2>Upload data</h2></div>
    <div class="panel-body">
      {@render transferControls(true)}
      {#if !uploadDraft && canUpload}
        {#if branchesLoading || !auth.loaded}
          <span role="status">Checking the upload destination…</span>
        {:else}
          <div class="row">
            <span role="status"
              >The upload destination could not be verified.
              {#if previousUpload}The previous upload is kept with its original destination.{/if}
              {#if previousUpload?.outcome?.kind === 'unknown'}Its outcome is unknown.{/if}
            </span>
            <button class="btn sm" onclick={statsError && !stats ? refreshAll : loadBranches}
              >Retry destination check</button
            >
          </div>
        {/if}
      {/if}
    </div>
  </section>
{/snippet}

<svelte:head><title>{name} | Sparkles</title></svelte:head>

<div class="page page-container">
  <header class="page-head">
    <nav class="breadcrumbs" aria-label="Breadcrumbs">
      <a href={resolve('/datasets')}>Datasets</a><Icon name="chevron" size={12} /><span
        aria-current="page">{name}</span
      >
    </nav>
    <div class="title">
      <div class="name row">
        <h1 class="mono">{name}</h1>
      </div>
      <div class="row meta">
        {#if info}<span class="muted">{info.type === 'mem' ? 'In-memory' : 'Persistent'}</span>{/if}
        {#if review && review.open > 0}
          <a
            class="review-link"
            href="{resolve('/memory')}?ds={encodeURIComponent(name)}&tab=inbox"
            title="Open the memory review inbox"
            ><ReviewBadge counts={review} text=" to review" /></a
          >
        {/if}
        {#if info?.reasoning}
          <span
            class="badge {info.reasoning.stale === false ? 'ok' : 'warn'}"
            title={info.reasoning.stale === false
              ? 'Inferences are up to date'
              : info.reasoning.stale
                ? 'Inferences are out of date. Run reasoning again.'
                : 'Inference status unknown'}
            >{info.reasoning.profile} reasoning{info.reasoning.stale === false
              ? ''
              : info.reasoning.stale
                ? ' · stale'
                : ''}</span
          >
        {/if}
        {#if branch}
          {#if shown}
            <span
              class="mono muted"
              title="Head commit of {shown.name}, made {fmtTime(shown.modified)}"
              >commit {shown.head}</span
            >
            {#if shown.protected}<span class="badge" title="Takes changes through merges only"
                ><Icon name="lock" size={10} /> protected</span
              >{/if}
            <span class="faint">modified {fmtRelative(shown.modified)}</span>
          {/if}
          <span class="mono faint">/{name}@{branch}/sparql</span>
        {:else}
          {#if info?.head != null}
            <span
              class="mono muted"
              title="Head commit{info.modified ? `, made ${fmtTime(info.modified)}` : ''}"
              >commit {info.head}</span
            >
            {#if info.modified}<span class="faint">modified {fmtRelative(info.modified)}</span>{/if}
          {/if}
          <span class="mono faint">{info?.endpoints?.query ?? `/${name}/sparql`}</span>
        {/if}
      </div>
      {#if info?.origin}
        {@const o = info.origin}
        <div class="faint origin">
          cloned from
          {#if app.datasets.some((d) => d.name === o.source.name)}<a
              class="mono"
              href={resolve('/datasets/[name]', { name: o.source.name })}>/{o.source.name}</a
            >{:else}<span class="mono">{o.source.name}</span>{/if}
          at commit {o.forkedFrom.seq}, {new Date(o.clonedAt).toLocaleString()}{originSummary(o)}
        </div>
      {/if}
    </div>
    <PageActions>
      <button class="btn" onclick={refreshAll} disabled={loading} aria-label="Refresh">
        {#if loading}<span class="spinner"></span>{:else}<Icon name="refresh" size={14} />{/if}<span
          class="lbl">Refresh</span
        >
      </button>
      <button class="btn primary" data-primary onclick={() => openQuery()}
        ><Icon name="query" size={14} /> Query</button
      >
      <a class="btn" data-primary href={explore('')}><Icon name="explore" size={14} /> Explore</a>
      {#if !revision && auth.can(name, 'admin')}
        <button
          class="btn"
          aria-label="Clone"
          onclick={() => (cloneOpen = true)}
          disabled={readOnly || !info}
          title={readOnly
            ? 'The server is read-only'
            : 'Copy this dataset into a new, independent dataset'}
          ><Icon name="copy" size={14} /><span class="lbl">Clone</span></button
        >
        <button
          class="btn danger"
          aria-label="Delete"
          onclick={() => (deleteTarget = name)}
          disabled={info?.declared === true}
          title={info?.declared ? api.DECLARED_TEXT : 'Delete this dataset and its files'}
          ><Icon name="trash" size={14} /><span class="lbl">Delete</span></button
        >
      {/if}
    </PageActions>
  </header>

  <!-- the state the page shows: a branch, and a past state of the figures -->
  {#if (hasBranches && branchList) || (isStatsTab && (stats || revision))}
    <div class="page-context">
      {#if hasBranches && branchList}
        <label class="form-row" title="The branch this page shows">
          Branch
          <select
            class="select mono"
            value={branch ?? MAIN}
            onchange={(e) => selectBranch(e.currentTarget.value)}
          >
            {#each branchList as b (b.name)}
              <option value={b.name}>{branchOption(b)}</option>
            {/each}
            {#if !shown}<option value={branch}>{branch}</option>{/if}
          </select>
        </label>
      {/if}
      {#if isStatsTab && (stats || revision)}
        <!-- the state the figures describe -->
        <form
          class="stats-at"
          onsubmit={(e) => {
            e.preventDefault();
            showStats(statsAt);
          }}
        >
          <label
            class="form-row"
            title="Show the figures of a past state: a commit number, commit:N, time:<RFC 3339> or snapshot:NAME"
          >
            State at
            <input
              class="input mono"
              class:invalid={!statsAtOk}
              placeholder="head"
              size="12"
              bind:value={statsAt}
            />
          </label>
          <button class="btn" disabled={!statsAtOk || loading}>Show</button>
          {#if revision}
            <span class="badge past" title="Historical statistics. Return to head for live actions."
              >Historical · {stats ? `commit ${stats.commit}` : revision}</span
            >
            <button
              type="button"
              class="btn ghost sm"
              onclick={() => {
                showStats('');
              }}>Back to head</button
            >
          {/if}
        </form>
      {/if}
    </div>
  {/if}

  {#if cloned}
    <div class="cloned row">
      <Icon name="check" size={14} />
      <span
        >Cloned into <span class="mono">/{cloned}</span>.{#if clonedHow}
          <span class="faint">The clone {clonedHow}.</span>{/if}</span
      >
      <a class="btn sm" href={resolve('/datasets/[name]', { name: cloned })}>Open</a>
      <span class="spacer"></span>
      <button class="btn ghost icon sm" aria-label="Dismiss" onclick={() => (cloned = null)}
        ><Icon name="x" size={12} /></button
      >
    </div>
  {/if}

  {#if statsError}
    <div class="error-box">
      <strong
        >{statsError instanceof api.ApiError && statsError.code === 'no-such-branch'
          ? `No branch named “${branch}”.`
          : statsError instanceof api.ApiError && statsError.status === 404
            ? `No dataset named “${name}”.`
            : 'Could not load statistics.'}</strong
      >
      <span class="muted">{api.errorMessage(statsError)}</span>
      {#if branch}
        <button class="btn sm" onclick={() => selectBranch(MAIN)}>Show main</button>
      {/if}
    </div>
  {/if}

  <Tabs.Root
    value={tab}
    onValueChange={(v) => {
      if (v && v !== tab) setTab(v as Tab);
    }}
    class="tw:gap-sp-4"
  >
    <div class="ds-tabs">
      <Tabs.List variant="underline" aria-label="Dataset" class="tw:w-full">
        {#each TABS as t (t.id)}
          <Tabs.Trigger id="ds-tab-{t.id}" value={t.id}>
            <span class="tab-icon"><Icon name={t.icon} size={14} /></span>
            {t.label}
          </Tabs.Trigger>
        {/each}
      </Tabs.List>
    </div>

    <Tabs.Content value="settings" id="ds-panel-settings">
      {#if tab === 'settings'}
        {#key name}
          <PanelBoundary title="Settings">
            <DatasetSettingsTab {name} {branch} {readOnly} canAdmin={auth.can(name, 'admin')} />
          </PanelBoundary>
        {/key}
      {/if}
    </Tabs.Content>

    {#if sourceCatalog.visible}
      <Tabs.Content value="sources" id="ds-panel-sources">
        {#if tab === 'sources'}
          {#key JSON.stringify([name, branch])}
            <PanelBoundary title="Sources">
              <DatasetSources ds={name} prefixes={app.prefixes(name)} onchanged={refreshAll} />
            </PanelBoundary>
          {/key}
        {/if}
      </Tabs.Content>
    {/if}

    <Tabs.Content value="communities" id="ds-panel-communities">
      {#if tab === 'communities'}
        {#key JSON.stringify([name, branch])}
          <PanelBoundary title="Communities">
            <CommunitiesPanel
              ds={name}
              {branch}
              initial={page.url.searchParams.get('community')}
              {readOnly}
              {prefixes}
              canAdmin={auth.can(name, 'admin')}
              canWrite={auth.can(name, 'write')}
            />
          </PanelBoundary>
        {/key}
      {/if}
    </Tabs.Content>

    <Tabs.Content value="overview" id="ds-panel-overview">
      {#if tab === 'overview'}
        {#if stats}
          <!-- headline numbers, as the chips of the Browse pages -->
          <div class="ov-chips tw:mb-sp-4">
            <StatChips
              items={[
                {
                  key: 'quads',
                  value: fmtInt(stats.quads),
                  label: stats.quads === 1 ? 'quad' : 'quads',
                },
                {
                  key: 'terms',
                  value: fmtInt(stats.terms),
                  label: stats.terms === 1 ? 'term' : 'terms',
                },
                {
                  key: 'graphs',
                  value: fmtInt(stats.graphs.length),
                  label: stats.graphs.length === 1 ? 'graph' : 'graphs',
                },
                {
                  key: 'predicates',
                  value:
                    fmtInt(stats.predicates.length) + (stats.predicates.length >= 100 ? '+' : ''),
                  label: stats.predicates.length === 1 ? 'predicate' : 'predicates',
                },
                {
                  key: 'classes',
                  value: fmtInt(stats.classes.length) + (stats.classes.length >= 100 ? '+' : ''),
                  label: stats.classes.length === 1 ? 'class' : 'classes',
                },
                ...(revision
                  ? []
                  : [
                      info?.type === 'mem'
                        ? { key: 'disk', value: 'In memory', label: '' }
                        : {
                            key: 'disk',
                            value: fmtBytes(stats.diskBytes),
                            label: stats.quota?.maxBytes
                              ? `of ${fmtBytes(stats.quota.maxBytes)} on disk`
                              : 'on disk',
                          },
                    ]),
              ]}
            />
          </div>

          <div class="cols">
            <div class="col">
              <!-- predicates -->
              <PanelBoundary title="Top predicates">
                <section class="panel">
                  <div class="panel-head">
                    <h2>Top predicates</h2>
                    <span class="faint">by triple count</span>
                  </div>
                  {#if stats.predicates.length === 0}
                    <p class="empty">
                      No triples yet. {#if revision}This revision is empty.{:else if canUpload}<a
                          href={withParams({ tab: 'data' }) + '#upload'}>Upload data</a
                        >{:else}Ask a dataset administrator for write access to import data.{/if}
                    </p>
                  {:else}
                    <table class="data bars">
                      <thead>
                        <tr
                          ><th>Predicate</th><th class="num">Triples</th><th
                            class="num"
                            title="Distinct subjects">Subj.</th
                          ><th class="num" title="Distinct objects">Obj.</th></tr
                        >
                      </thead>
                      <tbody>
                        {#each stats.predicates.slice(0, predShown) as p (p.iri)}
                          <tr>
                            <td class="bar-cell">
                              <span class="bar" style:width="{(p.count / maxPred) * 100}%"></span>
                              <button
                                class="linkish t-iri mono"
                                title="{p.iri}  (click to query)"
                                onclick={() => queryPredicate(p.iri)}
                                >{displayIri(p.iri, prefixes)}</button
                              >
                            </td>
                            <td class="num">{fmtInt(p.count)}</td>
                            <td class="num faint">{fmtCompact(p.distinctSubjects)}</td>
                            <td class="num faint">{fmtCompact(p.distinctObjects)}</td>
                          </tr>
                        {/each}
                      </tbody>
                    </table>
                    {#if stats.predicates.length > predShown}
                      <button class="btn ghost sm more" onclick={() => (predShown += 25)}
                        >Show more ({stats.predicates.length - predShown} hidden)</button
                      >
                    {/if}
                  {/if}
                </section>
              </PanelBoundary>

              <!-- classes -->
              <PanelBoundary title="Top classes">
                <section class="panel">
                  <div class="panel-head">
                    <h2>Top classes</h2>
                    <span class="faint">by rdf:type instances</span>
                  </div>
                  {#if stats.classes.length === 0}
                    <p class="empty">No typed resources.</p>
                  {:else}
                    <table class="data bars">
                      <thead><tr><th>Class</th><th class="num">Instances</th><th></th></tr></thead>
                      <tbody>
                        {#each stats.classes.slice(0, classShown) as c (c.iri)}
                          <tr>
                            <td class="bar-cell">
                              <span class="bar cls" style:width="{(c.instances / maxClass) * 100}%"
                              ></span>
                              <button
                                class="linkish t-iri mono"
                                title="{c.iri}  (click to list instances)"
                                onclick={() => queryClass(c.iri)}
                                >{displayIri(c.iri, prefixes)}</button
                              >
                            </td>
                            <td class="num">{fmtInt(c.instances)}</td>
                            <td class="num"
                              ><a class="faint" href={explore(c.iri)} title="Open in Explore"
                                ><Icon name="explore" size={13} /></a
                              ></td
                            >
                          </tr>
                        {/each}
                      </tbody>
                    </table>
                    {#if stats.classes.length > classShown}
                      <button class="btn ghost sm more" onclick={() => (classShown += 25)}
                        >Show more ({stats.classes.length - classShown} hidden)</button
                      >
                    {/if}
                  {/if}
                </section>
              </PanelBoundary>
            </div>

            <div class="col">
              {#if !revision}
                <!-- storage: base vs delta -->
                <PanelBoundary title="Storage">
                  <section class="panel">
                    <div class="panel-head">
                      <h2>Storage</h2>
                      <span class="spacer"></span>
                      {#if auth.can(name, 'admin')}
                        <button
                          class="btn sm"
                          onclick={() =>
                            startTask('Compaction', (beforeSend) =>
                              api.compact(target, beforeSend),
                            )}
                          disabled={acting != null || !delta?.dirty}
                          title={delta?.dirty
                            ? 'Merge pending updates into a freshly sorted base index'
                            : 'Nothing to compact'}
                        >
                          <Icon name="layers" size={13} /> Compact
                        </button>
                        <button
                          class="btn sm"
                          onclick={() => startTask('Dump', () => api.backup(name))}
                          disabled={acting != null || branch != null}
                          title={branch
                            ? 'Dumps cover main. Open main to write one.'
                            : "Write a zstd-compressed N-Quads dump (.nq.zst) into the server's backup directory"}
                        >
                          <Icon name="download" size={13} /> Server dump
                        </button>
                      {/if}
                    </div>
                    <div class="panel-body storage">
                      {#if delta}
                        <div
                          class="stack"
                          role="img"
                          aria-label="Base {stats.baseQuads} quads, {stats.deltaInserts} inserted, {stats.deltaDeletes} deleted"
                        >
                          <span class="base" style:width="{delta.base}%"></span>
                          <span class="del" style:width="{delta.del}%"></span>
                          <span class="ins" style:width="{delta.ins}%"></span>
                        </div>
                        <div class="stack-legend">
                          <span
                            ><i class="base"></i>Base index
                            <strong>{fmtInt(stats.baseQuads)}</strong></span
                          >
                          <span
                            ><i class="ins"></i>Inserted since compaction
                            <strong>+{fmtInt(stats.deltaInserts)}</strong></span
                          >
                          <span
                            ><i class="del"></i>Deleted
                            <strong>−{fmtInt(stats.deltaDeletes)}</strong></span
                          >
                        </div>
                        <p class="faint note">
                          {delta.dirty
                            ? 'Recent updates are kept apart from the sorted base index. Compacting merges them into the base.'
                            : 'Everything is in the sorted base index. Nothing to compact.'}
                        </p>
                      {/if}
                      <div class="caches">
                        {#if stats.compaction && !stats.at}
                          {@const c = stats.compaction}
                          {@const sum = compactionSummary(c)}
                          {@const last = lastCompaction(c)}
                          <div class="cache" data-testid="auto-compaction">
                            <span class="cname">Auto-compaction</span>
                            <span><strong>{sum.label}</strong></span>
                            <span class="faint">{sum.detail}</span>
                            {#if last}<span class="faint">{last}</span>{/if}
                            <span class="spacer"></span>
                            {#if auth.can(name, 'admin') && !readOnly && c.serverEnabled}
                              <button
                                class="btn sm"
                                onclick={() => toggleAutoCompaction(c)}
                                disabled={acting != null}
                                title={c.policy.enabled
                                  ? 'Stop compacting this dataset automatically'
                                  : 'Compact this dataset automatically when its delta grows'}
                              >
                                {c.policy.enabled ? 'Turn off' : 'Turn on'}
                              </button>
                            {/if}
                          </div>
                        {/if}
                        {#if stats.resultCache}
                          {@const rc = stats.resultCache}
                          <div class="cache">
                            <span class="cname">Result cache</span>
                            {#if rc.enabled}
                              <span
                                ><strong>{fmtInt(rc.entries)}</strong> entries, {fmtBytes(
                                  rc.bytes,
                                )}</span
                              >
                              <span
                                ><span class="faint">hit rate</span> <strong>{rate(rc)}</strong>
                                <span class="faint"
                                  >({fmtInt(rc.hits)} hits, {fmtInt(rc.misses)} misses)</span
                                ></span
                              >
                            {:else}
                              <span class="faint"
                                >disabled (<span class="mono">--result-cache-mb 0</span>)</span
                              >
                            {/if}
                            <span class="spacer"></span>
                            {#if auth.can(name, 'admin')}
                              <button
                                class="btn sm"
                                onclick={clearCache}
                                disabled={clearingCache || !rc.enabled || rc.entries === 0}
                                title="Drop cached query results for this dataset"
                              >
                                {#if clearingCache}<span class="spinner"></span>{:else}<Icon
                                    name="trash"
                                    size={12}
                                  />{/if} Clear cache
                              </button>
                            {/if}
                          </div>
                        {/if}
                        <div class="cache">
                          <span class="cname">Block cache</span>
                          <span
                            ><strong>{fmtInt(stats.cache.entries)}</strong> blocks, {fmtBytes(
                              stats.cache.bytes,
                            )}</span
                          >
                          <span
                            ><span class="faint">hit rate</span>
                            <strong>{rate(stats.cache)}</strong>
                            <span class="faint"
                              >({fmtInt(stats.cache.hits)} hits, {fmtInt(stats.cache.misses)} misses)</span
                            ></span
                          >
                        </div>
                      </div>
                    </div>
                  </section>
                </PanelBoundary>
              {/if}
            </div>
          </div>
        {:else if !statsError}
          <div class="empty"><span class="spinner"></span> Loading statistics…</div>
        {/if}
      {/if}
    </Tabs.Content>

    <Tabs.Content value="data" id="ds-panel-data">
      {#if tab === 'data'}
        {#if stats}
          <div class="cols">
            <div class="col">
              <!-- graphs -->
              <PanelBoundary title="Graphs">
                <section class="panel">
                  <div class="panel-head">
                    <h2>Graphs</h2>
                    <span class="faint">{stats.graphs.length}</span>
                  </div>
                  <table class="data">
                    <thead
                      ><tr
                        ><th>Graph</th><th class="num">Quads</th>{#if !revision}<th>Download</th><th
                            >Withdrawal</th
                          >{/if}</tr
                      ></thead
                    >
                    <tbody>
                      {#each stats.graphs as g (g.name ?? '')}
                        <tr>
                          <td class="mono gname" title={g.name ?? 'Default graph'}>
                            {#if g.name == null}<span class="muted">default graph</span>{:else}<span
                                class="t-iri">{displayIri(g.name, prefixes)}</span
                              >{/if}
                          </td>
                          <td class="num">{fmtInt(g.quads)}</td>
                          {#if !revision}<td class="tw:whitespace-nowrap"
                              ><a
                                download
                                href={deploymentPath(headUrl(target, g.name))}
                                aria-label={'Download ' + (g.name ?? 'default graph')}
                                >Download graph</a
                              ></td
                            ><td
                              >{#if g.name && !g.name.startsWith('urn:x-sparkles:')}{@const iri =
                                  g.name}
                                <button
                                  class="btn sm"
                                  aria-label={`Preview withdrawal of ${iri}`}
                                  onclick={() =>
                                    (withdrawal = {
                                      ds: target,
                                      target: { kind: 'graph', iri },
                                    })}>Preview withdrawal</button
                                >{/if}</td
                            >{/if}
                        </tr>
                      {/each}
                    </tbody>
                  </table>
                </section>
              </PanelBoundary>

              {#if !revision}
                <!-- branches and merges -->
                {#if !branchesUnsupported}
                  <PanelBoundary title="Branches">
                    <BranchesPanel
                      {name}
                      list={branchList}
                      error={branchesError}
                      loading={branchesLoading}
                      current={branch ?? MAIN}
                      canEdit={auth.can(name, 'admin') && !readOnly}
                      canMerge={auth.can(name, 'write') && !readOnly}
                      onreload={loadBranches}
                      onchange={refreshAll}
                      onselect={selectBranch}
                    />
                  </PanelBoundary>
                {/if}

                <!-- commit history -->
                <div id="history" bind:this={historySection}>
                  <PanelBoundary title="History">
                    <HistoryPanel
                      {name}
                      {branch}
                      {info}
                      refreshKey={refreshKick}
                      commit={linkedCommit}
                    />
                  </PanelBoundary>
                </div>

                <!-- named snapshots and retention -->
                <PanelBoundary title="Snapshots">
                  <SnapshotsPanel
                    {name}
                    {branch}
                    canEdit={auth.can(name, 'admin') && !readOnly}
                    refreshKey={refreshKick}
                    onchange={() => refreshKick++}
                  />
                </PanelBoundary>
              {/if}
            </div>

            <div class="col">
              {#if !revision}
                <!-- upload -->
                {#if uploadDraft && uploadIdentity && canUpload}
                  {#key uploadDraft}
                    {@const draft = uploadDraft}
                    {@const destination = uploadIdentity}
                    {@const unsupported = destination !== 'unreviewed' && !destination.supported}
                    {@const { name: uploadName, branch: uploadBranch } = splitTarget(draft.target)}
                    {@const files = draft.files}
                    {@const uploading = draft.stage != null}
                    {@const tableIssue = tableProblem(files, draft.tables)}
                    {@const patchIssue = patchProblem(files, draft.graph, destination)}
                    {@const held =
                      !files.length ||
                      activeTransfer != null ||
                      readOnly ||
                      tableIssue != null ||
                      patchIssue != null ||
                      draft.pendingDecisions ||
                      unsupported ||
                      draft.needsCheck ||
                      draft.blocked}
                    {@const outcome = draft.outcome}
                    <PanelBoundary title="Upload data">
                      <section class="panel" id="upload" tabindex="-1" use:importTarget>
                        <div class="panel-head"><h2>Upload data</h2></div>
                        <div class="panel-body upload">
                          {#if previousUpload}
                            <p class="warn">
                              The destination changed. The previous upload is kept with its original
                              destination.
                              {#if previousUpload.outcome?.kind === 'unknown'}Its outcome is
                                unknown.{/if}
                              Review this destination before choosing files again.
                            </p>
                          {/if}
                          <div
                            class="drop"
                            class:over={draft.dragging}
                            role="button"
                            tabindex="0"
                            aria-label="Drop RDF files here or press to choose files"
                            ondragover={(e) => {
                              e.preventDefault();
                              draft.dragging = true;
                            }}
                            ondragleave={() => (draft.dragging = false)}
                            ondrop={(e) => {
                              e.preventDefault();
                              draft.dragging = false;
                              addFiles(draft, e.dataTransfer?.files);
                            }}
                            onclick={() => fileInput?.click()}
                            onkeydown={(e) => {
                              if (e.key !== 'Enter' && e.key !== ' ') return;
                              e.preventDefault();
                              fileInput?.click();
                            }}
                          >
                            <Icon name="upload" size={20} />
                            <span><strong>Drop RDF files</strong> or click to choose</span>
                            {#if uploading}<span>New files will wait for the next upload.</span
                              >{/if}
                            <span class="faint"
                              >Turtle, N-Triples, N-Quads, TriG, RDF/XML, JSON-LD, OWL functional
                              syntax, TriX, Jena's RDF Thrift, RDF Protobuf and RDF/JSON, CSV or TSV
                              tables, and one RDF Patch at a time. Format comes from the file
                              extension.</span
                            >
                          </div>
                          <input
                            bind:this={fileInput}
                            type="file"
                            multiple
                            accept={UPLOAD_ACCEPT}
                            hidden
                            onchange={(e) => {
                              addFiles(draft, e.currentTarget.files);
                              e.currentTarget.value = '';
                            }}
                          />
                          {#if draft.queue.length}
                            <ul class="files">
                              {#each draft.queue as entry (entry.id)}
                                <li>
                                  <div class="row file-details">
                                    <span class="mono" title={entry.file.name}
                                      >{entry.file.name}</span
                                    >
                                    <span class="faint">{fmtBytes(entry.file.size)}</span>
                                    <button
                                      class="btn ghost icon sm"
                                      aria-label="Remove {entry.file.name}"
                                      disabled={uploading}
                                      onclick={() =>
                                        (draft.queue = draft.queue.filter(
                                          ({ id }) => id !== entry.id,
                                        ))}
                                    >
                                      <Icon name="x" size={12} />
                                    </button>
                                  </div>
                                  {#if entry.decision === 'review'}
                                    <div class="row duplicate">
                                      <span>Possible duplicate</span>
                                      <button
                                        class="btn sm"
                                        disabled={uploading}
                                        onclick={(e) =>
                                          setFileDecision(draft, entry.id, 'keep', e.currentTarget)}
                                        >Keep both</button
                                      >
                                      <button
                                        class="btn ghost sm"
                                        disabled={uploading}
                                        onclick={(e) =>
                                          setFileDecision(draft, entry.id, 'skip', e.currentTarget)}
                                        >Skip</button
                                      >
                                    </div>
                                  {:else if entry.decision === 'keep'}
                                    <span class="faint">Kept</span>
                                  {:else if entry.decision === 'skip'}
                                    <div class="row duplicate">
                                      <span class="faint">Skipped</span>
                                      <button
                                        class="btn ghost sm"
                                        disabled={uploading}
                                        onclick={(e) =>
                                          setFileDecision(draft, entry.id, 'keep', e.currentTarget)}
                                        >Keep file</button
                                      >
                                    </div>
                                  {/if}
                                </li>
                              {/each}
                            </ul>
                          {/if}
                          {#if files.some((file) => tableKind(file.name))}
                            <fieldset class="tables" disabled={uploading}>
                              <legend>CSV and TSV tables</legend>
                              <label class="field">
                                Base IRI <span class="faint"
                                  >(the namespace of the rows and columns; optional with a mapping
                                  or template)</span
                                >
                                <input
                                  class="input mono"
                                  bind:value={draft.base}
                                  placeholder="http://example.org/people/"
                                />
                              </label>
                              <label class="field">
                                Key column <span class="faint"
                                  >(optional; names each row, otherwise rows are numbered)</span
                                >
                                <input
                                  class="input mono"
                                  bind:value={draft.key}
                                  placeholder="id"
                                  disabled={draft.mapping != null}
                                />
                              </label>
                              <div class="field">
                                <span
                                  >Mapping or template <span class="faint"
                                    >(optional; CSVW metadata in JSON, or a CONSTRUCT query in a .rq
                                    file)</span
                                  ></span
                                >
                                <div class="row">
                                  {#if draft.mapping}
                                    <span class="mono">{draft.mapping.name}</span>
                                    <button
                                      class="btn ghost icon sm"
                                      aria-label="Remove {draft.mapping.name}"
                                      disabled={uploading}
                                      onclick={() => (draft.mapping = null)}
                                    >
                                      <Icon name="x" size={12} />
                                    </button>
                                  {:else}
                                    <button class="btn sm" onclick={() => mappingInput?.click()}>
                                      Choose a file
                                    </button>
                                  {/if}
                                </div>
                                <input
                                  bind:this={mappingInput}
                                  type="file"
                                  accept=".json,.jsonld,.rq,.sparql"
                                  aria-label="Mapping or template file"
                                  hidden
                                  onchange={(e) => {
                                    if (!draft.stage && draft === uploadDraft)
                                      draft.mapping = e.currentTarget.files?.[0] ?? null;
                                    e.currentTarget.value = '';
                                  }}
                                />
                              </div>
                              {#if tableIssue}<p class="faint warn">{tableIssue}</p>
                              {:else}
                                {#each files.filter((f) => tableKind(f.name)).slice(0, 1) as file}
                                  <TableSample
                                    {file}
                                    base={draft.base}
                                    key={draft.key}
                                    mapped={!!draft.mapping}
                                  />
                                {/each}
                              {/if}
                            </fieldset>
                          {/if}
                          {#if patchIssue}<p class="warn">{patchIssue}</p>{/if}
                          <label class="field">
                            Target graph <span class="faint"
                              >(optional; default graph when empty, ignored for quad formats)</span
                            >
                            <input
                              class="input mono"
                              bind:value={draft.graph}
                              disabled={uploading}
                              placeholder="http://example.org/graph/…"
                            />
                          </label>
                          <span role="status" class="sr-only">
                            {#if draft.stage}
                              {uploadStatus(draft.stage)}
                            {:else if outcome?.kind === 'accepted'}
                              Uploaded {fmtCount(outcome.count, 'file')}. {outcome.summary}
                            {:else if outcome?.kind === 'unknown'}
                              Upload outcome unknown. Review branch history before retrying.
                            {:else if outcome?.kind === 'rejected'}
                              Upload failed. {outcome.message}
                            {/if}
                          </span>
                          {@render transferControls(false)}
                          {#if outcome?.kind === 'rejected'}
                            <div class="error-box">
                              <strong>Upload failed.</strong>
                              {outcome.message}
                            </div>
                          {:else if outcome?.kind === 'unknown'}
                            <div class="error-box">
                              <strong>Upload outcome unknown</strong>
                              <p>
                                {outcome.message} The server may have committed this batch.
                              </p>
                              {#if outcome.graph}<p>
                                  Target graph <span class="mono">{outcome.graph}</span>
                                </p>{/if}
                              <p class="interrupted-files mono">{outcome.files.join(', ')}</p>
                              <div class="row duplicate">
                                <a
                                  class="btn sm"
                                  bind:this={reviewHistory}
                                  href={withParams({ tab: null }) + '#history'}
                                  onclick={() => refreshKick++}>Review branch history</a
                                >
                                {#if !draft.retryAcknowledged}
                                  <button class="btn sm" onclick={() => acknowledgeUpload(draft)}
                                    >I checked history</button
                                  >
                                {/if}
                              </div>
                            </div>
                          {:else if outcome?.kind === 'accepted'}
                            {@const commit = outcome.receipt?.committed
                              ? outcome.receipt.commit
                              : null}
                            {@const parent = commit ? commitParent(commit) : null}
                            <div class="receipt" class:none={outcome.receipt?.committed === false}>
                              <Icon
                                name={outcome.receipt?.committed === false ? 'info' : 'check'}
                                size={13}
                              />
                              <span>
                                Uploaded {fmtCount(outcome.count, 'file')}{outcome.summary
                                  ? ' · ' + outcome.summary
                                  : ''}{commit?.quads != null
                                  ? ` (${fmtInt(commit.quads)} quads after)`
                                  : ''}
                              </span>
                              {#if commit && parent != null}
                                <a
                                  class="btn ghost sm"
                                  title="Draw what this upload changed as a graph"
                                  onclick={(event) => {
                                    if (draft !== uploadDraft) event.preventDefault();
                                  }}
                                  href={diffGraphHref(
                                    resolve('/explore'),
                                    uploadName,
                                    `commit:${commit.seq}`,
                                    `commit:${parent}`,
                                    { branch: uploadBranch },
                                  )}><Icon name="graph" size={12} /> Show on graph</a
                                >
                              {/if}
                            </div>
                          {/if}
                          {#if unsupported || draft.needsCheck}
                            <div class="row">
                              {#if unsupported}
                                <span class="warn"
                                  >The server has not confirmed support for conditional uploads.</span
                                >
                              {/if}
                              <button class="btn sm" onclick={loadBranches}
                                >Retry destination check</button
                              >
                            </div>
                          {:else if destination !== 'unreviewed' && draft.needsReview(destination) && !uploading}
                            <div class="row">
                              <span class="warn"
                                >Review the current head before submitting these files.</span
                              >
                              <button
                                class="btn sm"
                                onclick={() => {
                                  if (draft === uploadDraft && destination === uploadIdentity) {
                                    draft.reviewedHead = destination.head;
                                    if (draft.outcome?.kind === 'rejected') draft.outcome = null;
                                  }
                                }}>Review head {destination.head}</button
                              >
                            </div>
                          {/if}
                          <div class="row upload-submit">
                            <span id="upload-target" class="faint"
                              >Dataset <strong>{uploadName}</strong> · Branch
                              <strong>{uploadBranch}</strong>
                              ·
                              {#if destination === 'unreviewed'}Unreviewed legacy upload. The server
                                cannot check the branch or head.{:else}Head {destination.head}{/if}</span
                            >
                            <span class="spacer"></span>
                            {#if destination !== 'unreviewed'}
                              <button
                                class="btn"
                                aria-describedby="upload-target"
                                title="Show what the files would change before they are committed"
                                disabled={held}
                                onclick={(e) =>
                                  (uploadPreview = { draft, opener: e.currentTarget })}
                                ><Icon name="eye" size={14} /> Preview</button
                              >
                            {/if}
                            <button
                              class="btn primary"
                              bind:this={uploadSubmit}
                              aria-describedby="upload-target"
                              disabled={held || draft.needsReview(destination)}
                              onclick={() => {
                                if (
                                  draft === uploadDraft &&
                                  destination === uploadIdentity &&
                                  !readOnly
                                )
                                  void uploads().submit(draft, destination);
                              }}
                            >
                              <Icon name="upload" size={14} /> Upload{files.length
                                ? ' ' + fmtCount(files.length, 'file')
                                : ''}{destination === 'unreviewed' ? ' unreviewed' : ''}
                            </button>
                          </div>
                        </div>
                      </section>
                    </PanelBoundary>
                  {/key}
                {:else if activeTransfer || canUpload}
                  {@render uploadCheck()}
                {/if}

                <!-- ingest (C18 §7.10) -->
                {#key name}
                  <PanelBoundary title="Document ingestion">
                    <IngestPanel
                      ds={name}
                      canWrite={auth.can(name, 'write') && !readOnly}
                      canAdmin={auth.can(name, 'admin')}
                    />
                  </PanelBoundary>
                {/key}
              {/if}
            </div>
          </div>
        {:else}
          {#if activeTransfer || (statsError && !uploadDraft && previousUpload && canUpload)}
            {@render uploadCheck()}
          {/if}
          {#if !statsError}
            <div class="empty"><span class="spinner"></span> Loading statistics…</div>
          {/if}
        {/if}
      {/if}
    </Tabs.Content>

    <Tabs.Content value="schema" id="ds-panel-schema">
      {#if tab === 'schema'}
        {#if stats}
          <div class="tab-stack">
            {#if !revision}
              <!-- SHACL validation -->
              <PanelBoundary title="Validation">
                <section class="panel" id="validate" bind:this={validateSection}>
                  <div class="panel-head">
                    <h2>Validate</h2>
                    {#if info?.endpoints?.shex}
                      <div class="segmented" role="group" aria-label="Validation language">
                        {#each [['shacl', 'SHACL'], ['shex', 'ShEx']] as const as [l, title] (l)}
                          <button aria-pressed={lang === l} onclick={() => setLang(l)}
                            >{title}</button
                          >
                        {/each}
                      </div>
                    {/if}
                    <span class="spacer"></span>
                    {#if lang === 'shex'}
                      {#if shexConforms != null}
                        <span class="badge {shexConforms ? 'ok' : 'danger'}">
                          <Icon name={shexConforms ? 'check' : 'alert'} size={12} />
                          {shexConforms ? 'Conforms' : 'Does not conform'}
                        </span>
                      {/if}
                    {:else if report && matches}
                      <span class="badge {report.conforms ? 'ok' : 'danger'}">
                        <Icon name={report.conforms ? 'check' : 'alert'} size={12} />
                        {report.conforms ? 'Conforms' : 'Does not conform'}
                      </span>
                    {/if}
                    {#if lang === 'shacl'}<a
                        class="btn ghost"
                        href={routes.shapes(name, { branch })}>Visual shape editor</a
                      >{/if}
                  </div>
                  {#if lang === 'shex'}
                    <ShexPanel
                      {name}
                      {branch}
                      {info}
                      {prefixes}
                      {namedGraphs}
                      {explore}
                      bind:conforms={shexConforms}
                    />
                  {/if}
                  <div class="panel-body shacl" hidden={lang === 'shex'}>
                    <TurtleEditor
                      bind:this={shapesEditor}
                      value={shapes}
                      onchange={(v) => (shapes = v)}
                      onformat={() => void formatShapes()}
                      label={shapesLabel(shapesSyntax)}
                    />
                    <div class="row shacl-opts">
                      <label class="inline">
                        <span class="faint">Syntax</span>
                        <select
                          class="select"
                          value={shapesSyntax}
                          onchange={(e) => setShapesSyntax(readShaclSyntax(e.currentTarget.value))}
                          aria-label="Shapes syntax"
                        >
                          <option value="turtle">Turtle</option>
                          <option value="shaclc">SHACLC</option>
                        </select>
                      </label>
                      <button
                        class="btn"
                        onclick={() => formatShapes()}
                        disabled={formattingShapes || !shapes.trim()}
                        title="Format (Shift+Alt+F)"
                      >
                        {#if formattingShapes}<span class="spinner"></span>{:else}<Icon
                            name="wand"
                            size={13}
                          />{/if} Format
                      </button>
                      {#if shapesLint.length}
                        <span
                          class="lint-status"
                          class:error={shapesLintCount.error > 0}
                          class:warning={shapesLintCount.error === 0 && shapesLintCount.warning > 0}
                          role="status"
                          title={shapesLint
                            .map((d) => `${d.line}:${d.column} ${d.message} [${d.rule}]`)
                            .join('\n')}
                        >
                          <Icon
                            name={shapesLintCount.error || shapesLintCount.warning
                              ? 'alert'
                              : 'info'}
                            size={12}
                          />
                          {lintSummary(shapesLint)}
                        </span>
                      {/if}
                      <label class="inline">
                        <span class="faint">Data graph</span>
                        <select class="select" bind:value={shaclGraph} aria-label="Data graph">
                          <option value="default">Default graph</option>
                          <option value="union">Union of all graphs</option>
                          {#each namedGraphs as g (g)}
                            <option value={g}>{displayIri(g, prefixes)}</option>
                          {/each}
                        </select>
                      </label>
                      {#if info?.reasoning}
                        <label
                          class="inline check"
                          title="Validate the data together with the materialized inferences"
                        >
                          <input type="checkbox" bind:checked={useInferences} /> Use inferences
                        </label>
                      {/if}
                      <span class="spacer"></span>
                      <button
                        class="btn"
                        onclick={downloadReport}
                        disabled={downloadingReport || !shapes.trim()}
                        title="Validate and download the report as Turtle"
                      >
                        {#if downloadingReport}<span class="spinner"></span>{:else}<Icon
                            name="download"
                            size={13}
                          />{/if} Revalidate and download (.ttl)
                      </button>
                      {#if validating}
                        <button class="btn" onclick={() => shaclCtl?.abort()}>Cancel</button>
                      {/if}
                      <button
                        class="btn primary"
                        onclick={validate}
                        disabled={validating || !shapes.trim()}
                      >
                        {#if validating}<span class="spinner"></span>{:else}<Icon
                            name="check"
                            size={14}
                          />{/if} Validate
                      </button>
                    </div>
                    {#if shaclError}<div class="error-box">
                        <strong>Validation failed.</strong>
                        {shaclError}
                      </div>{/if}
                    <ReportHistory runs={historyRuns} bind:selected={selectedRun} {matches} />
                    {#if report}
                      <p class="faint note">
                        {#if report.conforms}
                          The submitted data graph conformed to the shapes ({fmtMs(
                            savedRun.elapsed,
                          )}).
                        {:else}
                          {fmtInt(report.results.length)} result{report.results.length === 1
                            ? ''
                            : 's'}: {severityCounts}
                          ({fmtMs(savedRun.elapsed)}).
                        {/if}
                      </p>
                    {/if}
                  </div>
                  {#if lang === 'shacl' && report && report.results.length}
                    <ValidationQueue
                      items={report.results}
                      text={findingText}
                      label="SHACL findings"
                      >{#snippet children(visible)}<div class="shacl-results">
                          <table class="data">
                            <thead>
                              <tr
                                ><th>Focus node</th><th>Path</th><th>Value</th><th>Constraint</th
                                ><th>Severity</th><th>Message</th></tr
                              >
                            </thead>
                            <tbody>
                              {#each visible as r, i (i)}
                                <tr>
                                  <td class="mono cell">
                                    {#if r.focusNode.type === 'uri'}
                                      {@const iri = r.focusNode.value}
                                      <a
                                        class="focus t-iri"
                                        href={explore(iri)}
                                        title="{iri}  (open in Explore)">{focusLabel(iri)}</a
                                      >
                                    {:else}
                                      <TermView term={r.focusNode} prefixes={reportPrefixes} />
                                    {/if}
                                  </td>
                                  <td class="mono cell">
                                    {#if r.resultPath?.type === 'path'}<span class="t-iri"
                                        >{r.resultPath.value}</span
                                      >{:else}<TermView
                                        term={r.resultPath}
                                        prefixes={reportPrefixes}
                                      />{/if}
                                  </td>
                                  <td class="mono cell"
                                    ><TermView term={r.value} prefixes={reportPrefixes} /></td
                                  >
                                  <td class="cell" title={termText(r.sourceConstraintComponent)}
                                    >{componentName(r.sourceConstraintComponent)}</td
                                  >
                                  <td
                                    ><span class="badge {severityClass(r.severity)}"
                                      >{shName(r.severity)}</span
                                    ></td
                                  >
                                  <td class="cell msg" title={r.messages.join('\n')}>
                                    {#if r.messages[0]}<div>{r.messages[0]}</div>{/if}
                                    {#if r.resultPath || r.value}
                                      {@const comp = componentName(r.sourceConstraintComponent)}
                                      {@const absence = r.value
                                        ? { value: null, missingValue: false }
                                        : shaclTraceAbsence(comp)}
                                      <ValidationTraceStrip
                                        focus={r.focusNode}
                                        path={r.resultPath ?? null}
                                        value={r.value ?? absence.value}
                                        constraint={comp}
                                        severity={severityClass(r.severity) === 'warn'
                                          ? 'warning'
                                          : severityClass(r.severity) === 'iri'
                                            ? 'info'
                                            : 'violation'}
                                        missingValue={absence.missingValue}
                                        prefixes={reportPrefixes}
                                      />
                                    {/if}
                                  </td>
                                </tr>
                              {/each}
                            </tbody>
                          </table>
                        </div>{/snippet}</ValidationQueue
                    >
                  {/if}
                </section>
              </PanelBoundary>

              <!-- write-time validation -->
              <PanelBoundary title="Write-time validation">
                <WriteValidationPanel
                  {name}
                  {branch}
                  {prefixes}
                  refreshKey={refreshKick}
                  canEdit={auth.can(name, 'admin') && !readOnly}
                  onchange={() => validationKick++}
                />
              </PanelBoundary>
            {/if}

            <!-- the results of write-time validation over the commits -->
            <PanelBoundary title="Quality">
              <QualityCard
                {name}
                {branch}
                {prefixes}
                refreshKey={refreshKick + validationKick}
                at={revision ? (stats?.commit ?? null) : null}
                canEdit={auth.can(name, 'admin') && !readOnly}
              />
            </PanelBoundary>
          </div>
        {:else if !statsError}
          <div class="empty"><span class="spinner"></span> Loading statistics…</div>
        {/if}
      {/if}
    </Tabs.Content>

    <Tabs.Content value="views" id="ds-panel-views">
      {#if tab === 'views'}
        {#if stats}
          {#if revision}
            <p class="empty">
              Reasoning and index controls apply to the branch head. Return to head to inspect or
              configure them.
            </p>
          {:else}
            <div class="cols">
              <div class="col">
                <!-- reasoning -->
                <PanelBoundary title="Reasoning">
                  <ReasoningPanel
                    graphs={namedGraphs}
                    {name}
                    {branch}
                    canWrite={auth.can(name, 'write') && !readOnly}
                    {info}
                    {prefixes}
                    {explore}
                    readOnly={readOnly || !auth.can(name, 'admin')}
                    busy={acting != null}
                    onstart={startTask}
                    onchanged={refreshAll}
                  />
                </PanelBoundary>

                <!-- how DESCRIBE describes a resource -->
                <PanelBoundary title="Describe">
                  <DescribePanel {name} {branch} canEdit={auth.can(name, 'admin') && !readOnly} />
                </PanelBoundary>
              </div>

              <div class="col">
                <!-- full-text search -->
                <PanelBoundary title="Full-text search">
                  <FullTextPanel
                    {name}
                    {branch}
                    {prefixes}
                    predicates={stats.predicates.map((p) => p.iri)}
                    readOnly={readOnly || !auth.can(name, 'admin')}
                    busy={acting != null}
                    refreshKey={refreshKick}
                    onstart={startTask}
                    onstarted={() => taskKick++}
                    onchanged={refreshAll}
                  />
                </PanelBoundary>

                <!-- spatial index -->
                <PanelBoundary title="Spatial index">
                  <SpatialIndexPanel
                    {name}
                    {branch}
                    {prefixes}
                    readOnly={readOnly || !auth.can(name, 'admin')}
                    busy={acting != null}
                    refreshKey={refreshKick}
                    onstart={startTask}
                    onstarted={() => taskKick++}
                    onchanged={refreshAll}
                  />
                </PanelBoundary>

                <!-- vector indexes -->
                <PanelBoundary title="Vector indexes">
                  <VectorIndexPanel
                    {name}
                    {branch}
                    {prefixes}
                    predicates={stats.predicates.map((p) => p.iri)}
                    canAdmin={auth.can(name, 'admin')}
                    {readOnly}
                    busy={acting != null}
                    refreshKey={refreshKick}
                    onstart={startTask}
                    onstarted={() => taskKick++}
                    onchanged={refreshAll}
                  />
                </PanelBoundary>
              </div>
            </div>
          {/if}
        {:else if !statsError}
          <div class="empty"><span class="spinner"></span> Loading statistics…</div>
        {/if}
      {/if}
    </Tabs.Content>

    <Tabs.Content value="ops" id="ds-panel-ops">
      {#if tab === 'ops'}
        {#if stats}
          {#if revision}
            <p class="empty">
              Backups, operations, and tasks apply to the branch head. Return to head to manage
              them.
            </p>
          {:else}
            <div class="cols">
              <div class="col">
                <!-- backups in repositories -->
                <PanelBoundary title="Backups">
                  <BackupsPanel
                    {name}
                    {branch}
                    {info}
                    {readOnly}
                    refreshKey={refreshKick}
                    onstarted={() => taskKick++}
                    onchanged={refreshAll}
                  />
                </PanelBoundary>

                {#key name}
                  <PanelBoundary title="Operations">
                    <DatasetOperations
                      {name}
                      head={branch ? undefined : info?.head}
                      admin={auth.can(name, 'admin')}
                      {readOnly}
                    />
                  </PanelBoundary>
                {/key}
              </div>

              <div class="col">
                <PanelBoundary title="Tasks">
                  <section class="panel" bind:this={tasksSection}>
                    <div class="panel-head"><h2>Tasks</h2></div>
                    <div class="panel-body">
                      <TaskList dataset={target} refreshKey={taskKick} />
                    </div>
                  </section>
                </PanelBoundary>
              </div>
            </div>
          {/if}
        {:else if !statsError}
          <div class="empty"><span class="spinner"></span> Loading statistics…</div>
        {/if}
      {/if}
    </Tabs.Content>
  </Tabs.Root>
</div>

{#if uploadPreview}
  {#key uploadPreview}
    {@const { draft, opener } = uploadPreview}
    <ReviewedWrite
      ds={draft.target}
      subject="Upload of {fmtCount(draft.files.length, 'file')}"
      input={uploadInput(draft.queue, draft.graph, draft.tables)}
      problem={uploadProblem(draft)}
      review={(signal) => reviewUpload(draft, signal)}
      read={async (revision, extra) => {
        const to = reviewedUpload(revision);
        const batch = snapshotUpload(draft.target, draft.queue, draft.graph, draft.tables, to);
        return { report: await previewUpload(draft.target, batch, to, extra), canApply: true };
      }}
      label="Commit upload"
      oncommit={(revision) => commitUpload(draft, revision)}
      canWrite={canUpload && !readOnly}
      {prefixes}
      {opener}
      onclose={() => (uploadPreview = null)}
    />
  {/key}
{/if}

<DatasetDialogs bind:deleteTarget ondeleted={() => goto(resolve('/datasets'))} />
<CloneDialog
  bind:open={cloneOpen}
  source={name}
  {branch}
  hasInferences={!!info?.reasoning}
  graphs={stats?.graphs ?? []}
  onstarted={() => taskKick++}
/>

{#if withdrawal && withdrawal.ds === target && !revision}
  <SourceWithdrawalExplorer
    ds={withdrawal.ds}
    target={withdrawal.target}
    {prefixes}
    canWrite={canUpload && !readOnly}
    suggestions={{ graph: namedGraphs.filter((g) => !g.startsWith('urn:x-sparkles:')) }}
    onapplied={refreshAll}
    onclose={() => (withdrawal = null)}
  />
{/if}

<style>
  .review-link {
    text-decoration: none;
  }
  .title {
    display: grid;
    gap: 6px;
  }
  .title {
    min-width: 0;
  }
  .title h1 {
    font-family: var(--font-mono);
    font-size: var(--fs-xl);
    letter-spacing: -0.03em;
    overflow-wrap: anywhere;
  }
  .name {
    flex-wrap: wrap;
    gap: 6px 12px;
  }
  .meta {
    flex-wrap: wrap;
  }
  .meta {
    font-size: var(--fs-sm);
  }
  .origin {
    font-size: var(--fs-sm);
  }
  .cloned {
    padding: 8px 12px;
    border: 1px solid color-mix(in srgb, var(--ok) 35%, transparent);
    background: var(--ok-soft);
    border-radius: var(--r);
    font-size: var(--fs-sm);
  }
  a.btn {
    text-decoration: none;
  }
  .cols {
    display: grid;
    grid-template-columns: minmax(0, 1fr) var(--side-column);
    gap: var(--gap);
    align-items: start;
  }
  .col {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--gap);
    min-width: 0;
  }
  /* grid items default to their min-content width; keep wide tables inside the track */
  .col > section {
    min-width: 0;
  }
  .storage {
    display: grid;
    gap: 10px;
  }
  .stack {
    display: flex;
    height: 12px;
    border-radius: 6px;
    overflow: hidden;
    background: var(--surface-3);
  }
  .stack span {
    min-width: 0;
  }
  .stack .base,
  .stack-legend i.base {
    background: var(--iri);
  }
  .stack .ins,
  .stack-legend i.ins {
    background: var(--ok);
  }
  .stack .del,
  .stack-legend i.del {
    background: var(--danger);
  }
  .stack-legend {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 18px;
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  .stack-legend i {
    display: inline-block;
    width: 8px;
    height: 8px;
    border-radius: 2px;
    margin-right: 6px;
  }
  .stack-legend strong {
    color: var(--text);
    font-variant-numeric: tabular-nums;
    margin-left: 4px;
  }
  .note {
    font-size: var(--fs-sm);
  }
  .caches {
    display: grid;
    gap: 6px;
    padding-top: 10px;
    border-top: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .cache {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px 18px;
    min-height: 26px;
  }
  .cache .cname {
    color: var(--text-2);
    min-width: 88px;
  }
  .cache strong {
    font-variant-numeric: tabular-nums;
  }
  .shacl {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 10px;
  }
  .shacl[hidden] {
    display: none;
  }
  .shacl-opts {
    flex-wrap: wrap;
    gap: 8px;
  }
  .inline {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: var(--fs-sm);
    min-width: 0;
    max-width: 100%;
  }
  .inline .select {
    max-width: 260px;
  }
  .inline.check input {
    accent-color: var(--iri);
    margin: 0;
  }
  .shacl-results {
    border-top: 1px solid var(--border);
    overflow-x: auto;
  }
  .shacl-results table {
    table-layout: fixed;
    min-width: 560px;
  }
  .shacl-results th:nth-child(1) {
    width: 22%;
  }
  .shacl-results th:nth-child(2),
  .shacl-results th:nth-child(3) {
    width: 14%;
  }
  .shacl-results th:nth-child(4) {
    width: 15%;
  }
  .shacl-results th:nth-child(5) {
    width: 11%;
  }
  .shacl-results .cell {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12px;
  }
  .shacl-results .focus {
    color: var(--iri);
    text-decoration: none;
  }
  .shacl-results .focus:hover {
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .shacl-results .msg {
    color: var(--text-2);
  }
  table.bars td {
    height: 30px;
  }
  .bar-cell {
    position: relative;
    max-width: 0;
    width: 70%;
  }
  .bar {
    position: absolute;
    left: 6px;
    top: 5px;
    bottom: 5px;
    border-radius: 3px;
    background: color-mix(in srgb, var(--iri) 13%, transparent);
    pointer-events: none;
  }
  .bar.cls {
    background: color-mix(in srgb, var(--literal) 14%, transparent);
  }
  .linkish {
    all: unset;
    position: relative;
    cursor: pointer;
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--iri);
  }
  .linkish:hover {
    text-decoration: underline;
  }
  .linkish:focus-visible {
    box-shadow: var(--focus);
  }
  .more {
    margin: 4px 8px 8px;
  }
  .upload {
    display: grid;
    gap: 12px;
  }
  .drop {
    display: grid;
    justify-items: center;
    gap: 4px;
    padding: 20px 12px;
    border: 1.5px dashed var(--border-strong);
    border-radius: var(--r);
    text-align: center;
    color: var(--text-2);
    cursor: pointer;
    font-size: var(--fs-sm);
  }
  .drop:hover,
  .drop.over {
    border-color: var(--iri);
    background: color-mix(in srgb, var(--iri) 6%, transparent);
    color: var(--text);
  }
  .files {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 2px;
  }
  .files li {
    display: grid;
    gap: 4px;
    padding: 3px 4px 3px 8px;
    border-radius: 4px;
    background: var(--surface-2);
    font-size: var(--fs-sm);
  }
  .file-details {
    min-width: 0;
  }
  .duplicate,
  .upload-submit {
    flex-wrap: wrap;
  }
  .file-details .mono {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .interrupted-files {
    overflow-wrap: anywhere;
  }
  .tables {
    display: grid;
    gap: 10px;
    margin: 0;
    padding: 8px 10px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    min-width: 0;
  }
  .tables legend {
    padding: 0 4px;
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  .tables .warn {
    margin: 0;
    color: var(--warn);
    font-size: var(--fs-sm);
  }
  .receipt {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin: 0;
    font-size: var(--fs-sm);
    color: var(--ok);
  }
  .receipt.none {
    color: var(--text-2);
  }
  .progress {
    height: 6px;
    border-radius: 3px;
    background: var(--surface-3);
    overflow: hidden;
  }
  .progress span {
    display: block;
    height: 100%;
    background: var(--spark);
    transition: width 0.2s;
  }
  /* a row too narrow for every tab drops the icons before it scrolls */
  .ds-tabs {
    container: dataset-tabs / inline-size;
    min-width: 0;
  }
  @container dataset-tabs (max-width: 1099px) {
    .tab-icon {
      display: none;
    }
    .ds-tabs :global([data-slot='tabs-trigger']) {
      padding-inline: var(--sp-2);
    }
  }
  /* a stacked row (lib/tables.ts) gives the name a line of its own */
  :global(table[data-stack]) .gname {
    max-width: none;
    width: auto;
    white-space: normal;
  }
  .gname {
    max-width: 0;
    width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 12px;
  }
  .tab-stack {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--gap);
    min-width: 0;
  }
  @media (max-width: 1199px) {
    .cols {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  .stats-at {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  .stats-at input.invalid {
    border-color: var(--danger);
  }
  .badge.past {
    background: color-mix(in srgb, var(--warn) 14%, transparent);
    color: var(--warn);
  }
  .lint-status {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: var(--fs-sm);
    color: var(--text-2);
    white-space: nowrap;
  }
  .lint-status.warning {
    color: var(--warn);
  }
  .lint-status.error {
    color: var(--danger);
  }
</style>
