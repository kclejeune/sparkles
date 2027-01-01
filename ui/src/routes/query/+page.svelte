<script lang="ts">
  import { confirmWrite } from '$lib/instances.svelte';
  import { afterNavigate, goto } from '$app/navigation';
  import { getQueryScope } from './scope';
  import { page } from '$app/state';
  import { resolve } from '$app/paths';
  import { address, replaceAddress } from '$lib/address';
  import { onDestroy, onMount, tick, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import { formatShortcut, hasOpenModal, isMacPlatform, keymap, matches } from '$lib/keymap';
  import { Kbd } from '$components/ui/kbd';
  import { launcher, useCommands, useProvider } from '$lib/launcher.svelte';
  import { askThread, useAskContext } from '$lib/ask-thread.svelte';
  import { branchProvider } from '$lib/palette.svelte';
  import { auth } from '$lib/auth.svelte';
  import { branchOption, branchParam, MAIN, onBranch, onBranchLabel } from '$lib/branches';
  import { commitParent, receiptSummary } from '$lib/commits';
  import { diffGraphHref } from '$lib/diff-graph';
  import type { TimeFailure } from '$lib/timeline';
  import { LiveRun } from '$lib/live-run.svelte';
  import { stoppedError } from '$lib/progress';
  import { poll } from '$lib/poll';
  import { followedId, queryFollowers, type RunningQuery } from '$lib/running-queries';
  import { atLabel, normalizeAt, validAt } from '$lib/history';
  import {
    CHANGE_FILTERS,
    compareResults,
    filterDiff,
    isTooLarge,
    serverDiffReasoning,
    serverRows,
    serverSummary,
    supportsServerDiff,
    ROW_DIFF_LIMIT,
    rowAnnouncement,
    type ChangeFilter,
    type Mark,
  } from '$lib/rowdiff';
  import { timeFailure } from '$lib/timeline';
  import {
    coverage,
    coverageLabel,
    downloadFormats,
    emptyPreview,
    graphName,
    graphRows as statementRows,
    RAW_LIMIT,
    resultPreview,
    type Quad,
  } from '$lib/query-result';
  import { EXAMPLES } from '$lib/examples';
  import { RESULT_BYTES, DOWNLOAD_BYTES, type Progress } from '$lib/query-stream';
  import { fmtBytes, fmtCompact, fmtInt, fmtMs, formatSse } from '$lib/format';
  import { geoColumns } from '$lib/geo';
  import { locateEntities } from '$lib/locate';
  import { entityColumns, readAt } from '$lib/result-arcs';
  import { shortLabel, triplesToGraph, type Triple } from '$lib/graph';
  import { queryEdge } from '$lib/large-edges';
  import { addMissingPrefixes, applyMissingPrefixes, queryKind, RDF_TYPE, termKey } from '$lib/rdf';
  import { formatEditor } from '$lib/fmt-edit';
  import { formatAny, lintAny, patternLocal, patternNow } from '$lib/fmt-wasm';
  import FacetPanel from '$components/FacetPanel.svelte';
  import SelectionBar from '$components/SelectionBar.svelte';
  import { selection } from '$lib/selection.svelte';
  import { brushEdits, composeEdits, VALUES_CAP, type Brush } from '$lib/facets';
  import type { AnyEdit } from '$lib/pattern-edits';
  import { sameText } from '$lib/plan-pattern-link';
  import { PlanTrace } from '$lib/plan-pattern-trace.svelte';
  import { toSparql } from '$lib/rdf';
  import { lintCounts, lintSummary } from '$lib/lint-view';
  import { lintRunner } from '$lib/lint-runner';
  import { LatestRun } from '$lib/supersede';
  import { closeDraft, draftKey, readDrafts, type QTab } from '$lib/query-drafts';
  import { PROFILE_CHOICES, profileOf, REASONING_CHOICES } from '$lib/reasoning-choice';
  import { reasoningPref } from '$lib/reasoning-pref.svelte';
  import { load, save } from '$lib/storage';
  import { rejectionReport } from '$lib/write-validation';
  import {
    applyUpdate,
    branchRevision,
    confirmedReceipt,
    previewUpdate,
    type Revision,
  } from '$lib/validation-overlay';
  import GuardReportView from '$components/GuardReportView.svelte';
  import GraphView from '$components/GraphView.svelte';
  import LargeGraphView, { type LEdge, type LNode } from '$components/LargeGraphView.svelte';
  import PathPanel from '$components/PathPanel.svelte';
  import type { Picked } from '$components/EntityPicker.svelte';
  import * as pf from '$lib/paths';
  import { mergePaths, type PathOverlay } from '$lib/path-overlay';
  import { chooseRenderer, hasWebGL2, seed, type Renderer } from '$lib/overview';
  import Icon from '$components/Icon.svelte';
  import ExplainedPlan from '$components/ExplainedPlan.svelte';
  import LivePlan from '$components/LivePlan.svelte';
  import PlanProfile from '$components/PlanProfile.svelte';
  import PlanView from '$components/PlanView.svelte';
  import ResultMap from '$components/ResultMap.svelte';
  import RunningQueryProgress from '$components/RunningQueryProgress.svelte';
  import Modal from '$components/Modal.svelte';
  import LiveQuery from '$components/LiveQuery.svelte';
  import ReviewedWrite from '$components/ReviewedWrite.svelte';
  let liveOpen = $state(false);
  import { rowExplanations, rowWhyContext } from '$lib/result-why';
  import ResultTable from '$components/ResultTable.svelte';
  import ValidTime from '$components/ValidTime.svelte';
  import { clearTemporalInputs, temporalInputs } from '$lib/temporal';
  import TimeSlider, { type TimeChange } from '$components/TimeSlider.svelte';
  import Promote from '$components/dashboards/Promote.svelte';
  import SparqlEditor from '$components/SparqlEditor.svelte';
  import PatternPane, { type CountAnswer } from '$components/PatternPane.svelte';
  import { SchemaSource, type SchemaApi } from '$lib/pattern-schema';
  import QuestionHeader from '$components/QuestionHeader.svelte';
  import AnswerSummary from '$components/AnswerSummary.svelte';
  import CitationDrillDown from '$components/CitationDrillDown.svelte';
  import ReadReceiptBadge from '$components/ReadReceiptBadge.svelte';
  import { readScope as receiptScope } from '$lib/read-receipt';
  import StaleBadge from '$components/StaleBadge.svelte';
  import GlobalAnswer from '$components/GlobalAnswer.svelte';
  import { commitOf, rowCitation, type CitationRequest } from '$lib/citations';
  import { recallReasoning, turnKey } from '$lib/ask-thread';
  import {
    buildDefinition,
    formDefaults,
    inputType,
    isRequired,
    PARAM_TYPES,
    placeholder,
    queryVariables,
    runValues,
    saveProblems,
    savedSource,
    type FormValue,
    type ParamRow,
  } from '$lib/stored-queries';
  import * as askApi from '$lib/ask-api';
  import {
    answeredBy,
    askedFromRecords,
    askFailure,
    FIRST_STEP,
    followUpContext,
    graphColumns,
    loadAskPrefs,
    nextStep,
    routingLines,
    saveAskPrefs,
    type AskPrefs,
    type Turn,
    applyProposals,
    emptyExplanation,
    hasQuestion,
    isEmptyResult,
    isNotAQuery,
    loadAsked,
    nameFromQuestion,
    proposeParameters,
    questionTitle,
    rememberAsked,
    UPDATE_REFUSAL,
    type Asked,
    type Proposal,
    type TabCheck,
    type TabQuestion,
  } from '$lib/ask';
  import type { Handoff } from '$lib/handoff';
  import { parseCompact } from '$lib/compact';
  import TermView from '$components/TermView.svelte';
  import GraphListView, { type ListRow } from '$components/GraphListView.svelte';
  import LensMenu from '$components/LensMenu.svelte';
  import LensLegend from '$components/LensLegend.svelte';
  import QlRewriteInspector from '$components/QlRewriteInspector.svelte';
  import WhyDrawer, { type WhyDrawerTarget } from '$components/WhyDrawer.svelte';
  import {
    extractQlRewriteInfo,
    isSameAsPredicate,
    lookupReasoningComparison,
    processSameAsGraph,
    snapshotRevisionOf,
    upsertReasoningSnapshot,
    type ReasoningRunSnapshot,
    type ReasoningSnapshotEntry,
    type ReasoningSnapshotScope,
  } from '$lib/reasoning-ux';
  import { describe as lensDescribe, entryIds, nodeSwatch } from '$lib/lens';
  import { Lenses, resultState } from '$lib/lenses.svelte';

  /** The diagnosis of an empty result, fetched after the result is shown. */
  type EmptyDiagnosis =
    | { state: 'loading' }
    | { state: 'done'; d: askApi.Diagnosis }
    | { state: 'error' };
  type View = 'table' | 'graph' | 'map' | 'facets' | 'plan' | 'pattern' | 'raw' | 'explain';
  type Outcome = {
    queryId?: string;
    status: 'running' | 'done' | 'error';
    ds: string;
    /** The branch it ran on (null: `main`). */
    branch: string | null;
    kind: string;
    result?: api.SparklesResult;
    replay?: api.QueryReplay;
    identityConflict?: boolean;
    /** The conflict is in the shown answer, and not only in the one it is compared with. */
    answerConflict?: boolean;
    execution?: api.QueryOptions['execution'];
    progress?: Progress;
    storedName?: string;
    savedErrorSource?: ReturnType<typeof savedSource>;
    explainError?: { message: string; query: string };
    graphFilter?: string;
    /** In compare mode: the same query read at the left handle's commit. */
    base?: api.SparklesResult;
    /** Each completed pair owns its server comparison, even while another read is pending. */
    baseFrom?: { ds: string; at: string; against?: string; serverDiff?: ServerDiffState };
    /** The boolean for both reads, absent when the diff endpoint cannot repeat them. */
    diffReasoning?: boolean;
    /** Explain can use a different target and settings from the rows that stay in this tab. */
    explain?: api.ExplainResult &
      Pick<api.QueryOptions, 'reasoning' | 'reasoningProfile'> & {
        ds: string;
        evidence?: api.QueryReasoningConfig | null;
        branch: string | null;
      };
    updated?: { ms: number; result: api.UpdateResult | null };
    /**
     * The `reasoning=` the query ran with: `false` without inferences, `true` with the
     * materialized ones, a query-time mode, or none for the dataset's default.
     */
    reasoning?: api.Reasoning | null;
    /** The `reasoningProfile=` the query ran with. */
    reasoningProfile?: api.QueryTimeProfile;
    evidence?: api.QueryReasoningConfig | null;
    error?: api.ApiError | Error;
    view: View;
    startedAt: number;
    /** The running timer is independent of the start time of the displayed result. */
    runningSince?: number;
    elapsed?: number;
    controller?: AbortController;
    /** The operators of the running query, and of one that **Stop** ended. */
    live?: LiveRun;
    diagnosis?: EmptyDiagnosis;
    /** The answer (`TabQuestion.answered`) that brought this result. A run has none. */
    answerKey?: string;
    /** The text that ran, for the explanation of its plan (none for a stored query). */
    query?: string;
    /** The `at=` selector the query ran with, for revision-pinned reasoning comparisons. */
    at?: string;
    /** The selectors for the completed read or its retry after an error. */
    selection?: TimeChange;
    /** The target and selectors of the read that owns the running request. */
    pendingRead?: { target: string; selection: TimeChange };
    /** The id of the running read, which the server lists it under. */
    requestId?: string;
    /** The main read has answered, while the comparison's other read still runs. */
    readEnded?: boolean;
    /** A background refusal, reported once when this outcome is selected. */
    notice?: TimeFailure;
    /** The row limit (`send`) the query ran with, for pinned reasoning comparisons. */
    limit?: number;
    /** The text of an **Explain** outcome. */
    explainQuery?: string;
    /** Whether **Explain why** is open on a failed query. */
    whyOpen?: boolean;
  };

  const DEFAULT_QUERY = EXAMPLES[0].query;
  const previousDataset = app.current;
  const readScope = getQueryScope();
  const navigation = readScope();
  // An access remount restores the controls from the shallow address. Only a
  // new navigation can request an automatic history read.
  const urlParams = navigation ? page.url.searchParams : address().searchParams;
  const fromUrl = urlParams.has('at') || urlParams.has('from') || urlParams.has('against');

  // The layout mounts only for a confirmed reader. Never restore an unowned
  // browser draft (which may contain a private saved query) into a signed-in session.
  const draftOwner = auth.caller!;
  let scopeKey = $state(draftKey(app.current, app.queryBranch, draftOwner));
  type QuerySettings = {
    limit?: number;
    editorH?: number;
  };
  const legacyOptions = load<QuerySettings>('sparkles.queryTabs', {});
  const initial = untrack(() =>
    readDrafts(scopeKey, draftOwner === 'local' && previousDataset === app.current),
  );
  let closed = $state(initial.closed);
  const STORE_KEY = 'sparkles.querySettings';
  const FORMAT_ON_RUN_KEY = 'sparkles.formatOnRun';
  const LINT_KEY = 'sparkles.lint';
  const LIMITS = [1_000, 10_000, 100_000, 1_000_000];

  const saved = load<QuerySettings>(STORE_KEY, legacyOptions);
  let tabs = $state<QTab[]>(
    initial.tabs.length ? initial.tabs : [{ id: newId(), title: 'Query 1', query: DEFAULT_QUERY }],
  );
  let activeId = $state(initial.active || untrack(() => tabs[0].id));
  let limit = $state(LIMITS.includes(saved.limit ?? 0) ? saved.limit! : 10_000);
  let editorH = $state(Math.min(Math.max(saved.editorH ?? 260, 120), 900));
  /**
   * The mode and profile of the reasoning selector (spec F17 §2.1), which Ask and Explore's
   * facets read with too.
   */
  const reasoningMode = $derived(reasoningPref.mode);
  const reasoningProfile = $derived(reasoningPref.profile);
  const queryTime = $derived(reasoningPref.queryTime);
  let outcomes = $state<Record<string, Outcome>>({});
  /**
   * The last result of each tab that reached the screen. While the slider moves, a read that
   * is superseded or refused puts it back, whichever reads were in flight in between.
   */
  const lastShown: Record<string, Outcome> = {};

  let savedOpen = $state(false);
  let formatMenuOpen = $state(false);
  /** Branch, revision, reasoning and row limit share one options editor. */
  let optionsOpen = $state(false);
  let formatting = $state(false);
  /** Format the query before each Run (per viewer, off by default). */
  let formatOnRun = $state(load<boolean>(FORMAT_ON_RUN_KEY, false) === true);
  $effect(() => save(FORMAT_ON_RUN_KEY, formatOnRun));
  /** Lint the query while it is edited (per viewer, on by default). */
  let lintOn = $state(load<boolean>(LINT_KEY, true) !== false);
  $effect(() => save(LINT_KEY, lintOn));
  let lintDiagnostics = $state<api.LintDiagnostic[]>([]);
  /** the server refused linting (turned off, or not for this caller): stop asking */
  let lintRefused = false;
  const lintCount = $derived(lintCounts(lintDiagnostics));
  const fixable = $derived(lintDiagnostics.some((d) => d.fix));
  let renaming = $state<string | null>(null);
  let editor: SparqlEditor | undefined = $state();

  // the Pattern pane beside the editor (spec U08): open or not and its width, per viewer
  const PATTERN_KEY = 'sparkles.patternPane';
  const patternSaved = load<{ open?: boolean; w?: number }>(PATTERN_KEY, {});
  let patternOpen = $state(patternSaved.open === true);
  let patternW = $state(Math.min(Math.max(patternSaved.w ?? 480, 240), 1400));
  $effect(() => save(PATTERN_KEY, { open: patternOpen, w: patternW }));
  let pattern: PatternPane | undefined = $state();
  /** On a phone the editor and the pane are two tabs over the same query (§2.6). */
  let phoneTab = $state<'text' | 'pattern'>('text');
  let isPhone = $state(false);
  $effect(() => {
    if (typeof matchMedia !== 'function') return;
    const m = matchMedia('(max-width: 760px)');
    isPhone = m.matches;
    const on = () => (isPhone = m.matches);
    m.addEventListener('change', on);
    return () => m.removeEventListener('change', on);
  });
  const patternShown = $derived(patternOpen && (!isPhone || phoneTab === 'pattern'));

  // the plan drawn on the pattern (spec U04 §11): a switch shared by the Plan and Pattern
  // tabs, per viewer, and the operator selected in either view
  const PLAN_PATTERN_KEY = 'sparkles.planOnPattern';
  let planOnPattern = $state(load<boolean>(PLAN_PATTERN_KEY, false) === true);
  $effect(() => save(PLAN_PATTERN_KEY, planOnPattern));
  let planSel = $state<string | null>(null);
  let planHover = $state<string | null>(null);
  /** the operator of the element under the pointer on the pattern, lit in the tree */
  let planPoint = $state<string | null>(null);
  /** Where a result's plan ran: its commit, or the head, and its branch. */
  function resultHeader(o: Outcome): string {
    const c = o.result?.meta.commit;
    return `${typeof c === 'number' ? `commit ${c}` : 'the head'}${o.branch ? ` on ${o.branch}` : ''}`;
  }
  /** The live plan on screen (spec U04 §2.1): the plan of a running query, unless a result
   * is shown or another tab was chosen, and the plan of a query that was stopped. */
  const liveRun = $derived.by(() => {
    const o = outcomes[activeId];
    if (!o?.live?.progress) return null;
    return o.status !== 'running' || (o.live.chosen ?? !o.result) ? o.live : null;
  });
  /** The selected result tab. */
  const viewShown = $derived(liveRun ? 'plan' : outcomes[activeId]?.view);
  /** The plan of the active tab's outcome and the text it is of, when there is one: the live
   * plan while it is on screen, the
   * plan of a failed query while **Explain why** is open, the explanation when the Explain
   * view is open or there is no result's plan, since an Explain keeps the result of the run
   * before it, and else the result's. A saved query's run has a plan but no text here, so its
   * numbers show and nothing is highlighted. */
  const planSource = $derived.by(() => {
    const o = outcomes[activeId];
    if (!o) return null;
    if (liveRun?.plan)
      return {
        kind: 'live' as const,
        plan: liveRun.plan,
        text: liveRun.text,
        executed: true,
        running: o.status === 'running',
        header: o.status === 'running' ? 'the running query' : 'the stopped query',
        run: liveRun,
      };
    const failed = o.error instanceof api.ApiError ? o.error.body : undefined;
    if (o.status === 'error' && o.whyOpen && failed?.plan && o.query)
      return {
        kind: 'error' as const,
        plan: failed.plan as api.PlanNode,
        text: o.query,
        executed: true,
        header: `${typeof failed.commit === 'number' ? `commit ${failed.commit}` : 'the head'}${o.branch ? ` on ${o.branch}` : ''}`,
      };
    const explained = !!(o.explain?.plan && o.explainQuery);
    const ran = !!o.result?.meta?.plan;
    if (explained && (o.view === 'explain' || !ran))
      return {
        kind: 'explain' as const,
        plan: o.explain!.plan,
        text: o.explainQuery!,
        executed: false,
        header: `the head${o.explain!.branch ? ` on ${o.explain!.branch}` : ''}`,
      };
    if (ran)
      return {
        kind: 'result' as const,
        plan: o.result!.meta.plan!,
        text: o.query ?? null,
        executed: true,
        header: resultHeader(o),
      };
    return null;
  });
  // a new plan starts with nothing selected; the source is a new object whenever the view
  // changes, so the reset follows the plan itself
  // a live plan is another object after each event, and the same plan until its run ends
  const planShown = $derived(planSource?.kind === 'live' ? planSource.run : planSource?.plan);
  $effect(() => {
    void planShown;
    planSel = null;
    planHover = null;
    planPoint = null;
  });
  // the plan's operators and the query's text (spec U04): an operator marks its patterns in the
  // editor and lights them on the pattern, and either of them selects the operator
  const planTrace = new PlanTrace(
    () => planSource,
    () => active.query,
  );
  /** The tree of the plan is on screen, or a pattern that draws its numbers. The switch
   * alone is a preference, which outlives both. */
  const planOpen = $derived.by(() => {
    const o = outcomes[activeId];
    if (!o || !planSource) return false;
    if (
      planSource.kind === 'live' ||
      planSource.kind === 'error' ||
      (planOnPattern && patternShown)
    )
      return true;
    // an error covers the views of the run before it
    if (o.status === 'error') return false;
    if (planSource.kind === 'explain') return o.view === 'explain';
    return o.view === 'plan' || (o.view === 'pattern' && planOnPattern && !!o.query);
  });
  const planFocus = $derived(planOpen ? (planHover ?? planPoint ?? planSel) : null);
  /** An operator chosen in the tree: its first pattern scrolls into view in the editor. */
  function selectOperator(id: string) {
    planSel = id;
    const [first] = planTrace.marks(id);
    if (first) editor?.reveal(first);
  }
  /** The caret moved in the editor: the operator that evaluates that place is selected. */
  function placeInPlan(offset: number) {
    if (planOpen && !planTrace.stale) planSel = planTrace.at(offset);
  }
  /** Show an operator in the plan tree it comes from, the Explain view's or the Plan tab's,
   * with it selected (the phone's sheet). */
  function showInPlan(id: string, kind = planSource?.kind) {
    planSel = id;
    const o = outcomes[activeId];
    // the tree of a failed or a running query is open already, since the numbers come from it
    if (o && kind && kind !== 'error' && kind !== 'live')
      o.view = kind === 'explain' ? 'explain' : 'plan';
  }

  /** Alt+P: open the pane and focus it, or move focus back to the editor, or close it. */
  async function togglePattern(from: 'editor' | 'pane' | 'page') {
    if (!patternOpen) {
      patternOpen = true;
      if (isPhone) phoneTab = 'pattern';
      await tick();
      pattern?.focus();
    } else if (from === 'pane') {
      if (isPhone) {
        phoneTab = 'text';
        await tick();
      } else patternOpen = false;
      editor?.focus();
    } else {
      if (isPhone) phoneTab = 'pattern';
      await tick();
      pattern?.focus();
    }
  }

  function startPatternSplit(e: PointerEvent) {
    e.preventDefault();
    const x0 = e.clientX;
    const w0 = patternW;
    const move = (ev: PointerEvent) =>
      (patternW = Math.min(Math.max(w0 - (ev.clientX - x0), 240), window.innerWidth - 240));
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  }

  // graph options
  let hideTypes = $state(false);
  let hideLiterals = $state(false);
  let collapseSameAs = $state(false);
  let whyTarget = $state<WhyDrawerTarget | null>(null);
  let reasoningStatus = $state<{ target: string; config: api.QueryReasoningConfig | null }>();
  /** Per-tab snapshots keyed by (tabId, dataset, branch, revision, queryText) for live comparison. */
  let reasoningSnapshots = $state<Record<string, ReasoningSnapshotEntry>>({});
  type ComparisonJob = { controller: AbortController; progress?: Progress };
  let comparisons = $state<Record<string, ComparisonJob>>({});
  const comparingReasoning = $derived(comparisons[activeId]);
  let explaining = $state<Record<string, AbortController>>({});
  let maxNodes = $state(400);
  /** The renderer the toolbar switch chose; `null` follows the node count (spec U06 §2.1). */
  let rendererOverride = $state<Renderer | null>(null);
  let webglOk = $state(true);
  let webglReason = $state<string | null>(null);
  let largeSelected = $state<string | null>(null);
  /** Node counts the canvas renderer draws at most; larger choices offer WebGL only. */
  const CANVAS_MAX = 2500;
  let gCols = $state<{ s: string; p: string; o: string }>({ s: '', p: '', o: '' });

  const active = $derived(tabs.find((t) => t.id === activeId) ?? tabs[0]);
  const outcome = $derived(outcomes[activeId]);
  const ds = $derived(app.current);
  /** The `branch` field: the branch to read and write, or empty for `main`. */
  const branch = $derived(branchParam(app.queryBranch));
  /** The dataset on that branch, as the API client takes it. */
  const target = $derived(ds ? onBranch(ds, branch) : null);
  const queryReasoningConfig = $derived(
    reasoningStatus?.target === target ? reasoningStatus.config : null,
  );
  const prefixes = $derived(app.prefixes(outcome?.ds ?? ds));
  const kind = $derived(queryKind(active.query));
  const reasoningInfo = $derived(app.datasets.find((d) => d.name === ds)?.reasoning ?? null);

  // Load dataset query-time reasoning configuration (including OWL 2 QL profile compatibility).
  $effect(() => {
    const t = target;
    reasoningStatus = undefined;
    if (!t) return;
    const ctl = new AbortController();
    void api
      .queryReasoningStatus(t, ctl.signal)
      .then((cfg) => {
        if (!ctl.signal.aborted) reasoningStatus = { target: t, config: cfg };
      })
      .catch(() => {});
    return () => ctl.abort();
  });

  function snapshotLabel(
    r: api.Reasoning | undefined,
    p: api.QueryTimeProfile | undefined,
  ): string {
    if (r === false) return 'Off';
    if (r === 'materialized' || r === true) return 'Materialized';
    if (r === 'demand' || r === 'auto') {
      return p ? `${r} (${p})` : r;
    }
    return 'Default';
  }

  function recordReasoningSnapshot(
    scope: ReasoningSnapshotScope,
    r: api.Reasoning | undefined,
    p: api.QueryTimeProfile | undefined,
    result: api.SparklesResult,
    elapsedMs: number,
  ) {
    const snap: ReasoningRunSnapshot = {
      mode: r === undefined ? '' : String(r),
      profile: p ?? '',
      label: snapshotLabel(r, p),
      ...coverage(result),
      elapsedMs,
    };
    reasoningSnapshots = upsertReasoningSnapshot(reasoningSnapshots, scope, r === false, snap);
  }

  function comparisonScope(tabId: string, o: Outcome): ReasoningSnapshotScope | null {
    if (
      o.identityConflict ||
      !o.result ||
      !resultState(o.result) ||
      o.limit == null ||
      (!o.query && !o.replay)
    )
      return null;
    return {
      tabId,
      dataset: o.ds,
      branch: o.branch,
      revision: snapshotRevisionOf(o.result),
      // Parameter values stay inside the replay closure. Never reuse a stored run's baseline.
      queryText: o.query ?? JSON.stringify([o.storedName, o.startedAt]),
      limit: o.limit,
      execution: o.execution,
      graphScope: o.result.meta.graphScope,
      datasetId: o.result.meta.datasetId,
    };
  }

  async function compareAgainstOff() {
    const o = outcome;
    const tabId = activeId;
    const scope = o && comparisonScope(tabId, o);
    if (!scope || o.status !== 'done' || !o.result || o.reasoning === false || comparingReasoning)
      return;
    const controller = new AbortController();
    comparisons[tabId] = { controller };
    const job = comparisons[tabId];
    const preview = {
      rows: scope.limit,
      bytes: RESULT_BYTES,
      progress: (p: Progress) => {
        job.progress = p;
      },
    };
    const t0 = performance.now();
    try {
      const { result: res, identityConflict } = o.replay
        ? { result: await o.replay.compareOff(preview, controller.signal), identityConflict: false }
        : await api.queryWithReplay(onBranch(o.ds, o.branch), o.query!, {
            send: scope.limit,
            reasoning: false,
            at: scope.revision,
            execution: o.execution,
            preview,
            signal: controller.signal,
          });
      if (controller.signal.aborted || outcomes[tabId]?.result !== o.result) return;
      if (
        identityConflict ||
        snapshotRevisionOf(res) !== scope.revision ||
        res.queryType !== o.result.queryType ||
        (scope.datasetId && res.meta.datasetId !== scope.datasetId && !o.replay) ||
        (!o.replay && scope.graphScope !== res.meta.graphScope)
      )
        throw new Error('The server did not confirm the same revision and graph scope.');
      recordReasoningSnapshot(
        scope,
        false,
        undefined,
        res,
        res.meta.timing?.totalMs ?? performance.now() - t0,
      );
    } catch (e) {
      if (!controller.signal.aborted) toasts.error('Could not compare against Off reasoning', e);
    } finally {
      if (comparisons[tabId] === job) delete comparisons[tabId];
    }
  }

  const activeComparison = $derived.by(() => {
    const o = outcome;
    if (!o || o.view === 'explain' || o.reasoning === false) return null;
    const scope = comparisonScope(activeId, o);
    return scope && lookupReasoningComparison(reasoningSnapshots, scope);
  });

  const qlSummary = $derived.by(() => {
    const o = outcome;
    const explaining = o?.view === 'explain';
    const result = explaining ? undefined : o?.result;
    const settings = explaining ? o.explain : o;
    return extractQlRewriteInfo({
      explain: explaining ? o.explain : undefined,
      plan: result?.meta.plan,
      derivation: result?.derivation,
      owlQl: settings?.evidence?.owlQl ?? null,
      reasoning: settings?.reasoning,
      profile: settings?.reasoningProfile ?? settings?.evidence?.profile,
    });
  });
  /** The run options that differ from their defaults, on the Options button. */
  const optionsSummary = $derived(
    [
      kind !== 'UPDATE' && reasoningMode
        ? reasoningMode === 'false'
          ? 'no inferences'
          : `${reasoningMode}${queryTime && reasoningProfile ? ` ${reasoningProfile}` : ''}`
        : '',
      app.queryBranch,
      app.queryAt ? `at ${app.queryAt}` : '',
      limit !== 10_000 ? `${fmtCompact(limit)} rows` : '',
    ]
      .filter(Boolean)
      .join(' · '),
  );
  /** The `at` field: a past state to read, or empty for the head. */
  const atOk = $derived(validAt(app.queryAt));
  // --- the time slider (docs/specs/U01-time-slider.md) ---------------------------------

  /** The slider bar under the toolbar, opened by History (`H`). */
  let timeOpen = $state(fromUrl);
  /** Compare mode: the left handle's commit (`from`), with the right handle's marked against it. */
  let compare = $state(urlParams.has('from') || urlParams.has('against'));
  let timeFrom = $state(urlParams.get('from') ?? '');
  /** Compare with the head of another branch instead of an earlier commit (`against`). */
  let timeAgainst = $state(urlParams.get('against') ?? '');
  let slider: TimeSlider | undefined = $state();
  // A 410 can precede the catalog load or arrive with History hidden.
  let unavailable = $state<Record<string, { target: string; failure: TimeFailure }>>({});
  let changeFilter = $state<ChangeFilter>('all');
  /** Focus is in the results, so Play waits. */
  let resultsFocused = $state(false);

  /** The schema reads of the Pattern pane's pickers, under the caller's view. */
  const patternSchemaApi: SchemaApi = {
    summary: (name, opts) => api.schemaSummary(name, opts),
    page: (name, list, cursor, opts) => api.schemaPage(name, list, cursor, opts),
    profile: async (name, cls, opts) =>
      (await api.schemaProfiles(name, { classes: [cls], ...opts })).classes.find(
        (c) => c.class === cls,
      ) ?? null,
  };

  /** The state the Pattern pane's pickers and count read: the At field when it is valid. */
  const patternAt = $derived.by(() => {
    try {
      return normalizeAt(app.queryAt) ?? undefined;
    } catch {
      return undefined;
    }
  });
  /** The schema behind the Pattern pane's pickers, at the page's branch and state (U08 §3.1). */
  let schemaMemo: { key: string; source: SchemaSource } | null = null;
  const patternSchema = $derived.by(() => {
    if (!target) return null;
    // one source per dataset, branch and state, so a field that changes back reads nothing
    const key = `${target}|${patternAt ?? ''}`;
    if (schemaMemo?.key !== key)
      schemaMemo = { key, source: new SchemaSource(patternSchemaApi, target, patternAt) };
    return schemaMemo.source;
  });

  /** Count the matches of the Pattern pane's pattern under a five-second timeout (§2.2). */
  async function patternCount(sparql: string, signal: AbortSignal): Promise<CountAnswer> {
    if (!target || !ds) throw new Error('No dataset is selected');
    try {
      const rows = await api.select(target, addMissingPrefixes(sparql, app.prefixes(ds)), {
        timeout: 5,
        at: patternAt,
        signal,
      });
      // the count is the only column, whatever alias the query needed
      const n = rows[0] ? Object.values(rows[0])[0] : undefined;
      return n && n.type === 'literal' ? Number(n.value) : 0;
    } catch (e) {
      if (e instanceof api.ApiError && e.status === 408) return 'timeout';
      throw e;
    }
  }

  /** The dataset's branches, offered in the Branch field (null: it has none). */
  let branchList = $state<api.Branch[] | null>(null);
  $effect(() => {
    const name = ds;
    branchList = null;
    if (!name) return;
    const ctl = new AbortController();
    api
      .branches(name, ctl.signal)
      .then((l) => {
        if (!ctl.signal.aborted && ds === name) branchList = l.branches;
      })
      .catch(() => {});
    return () => ctl.abort();
  });
  /** Named snapshots of the dataset, offered in the `at` field. */
  let snapshotNames = $state<string[]>([]);
  $effect(() => {
    const name = target;
    snapshotNames = [];
    if (!name) return;
    const ctl = new AbortController();
    api
      .snapshots(name, ctl.signal)
      .then((l) => {
        if (!ctl.signal.aborted && target === name) snapshotNames = l.snapshots.map((s) => s.ref);
      })
      .catch(() => {});
    return () => ctl.abort();
  });
  /**
   * `reasoning=` from the selector: none for the dataset's default, and `false` for Off,
   * which also leaves out RDFS on read and the dataset's query-time default.
   */
  const reasoningFor = (_name?: string | null): api.Reasoning | undefined =>
    reasoningPref.reasoning;
  /** `reasoningProfile=` of the selector's demand or auto mode. */
  const profileFor = (r: api.Reasoning | null | undefined): api.QueryTimeProfile | undefined =>
    profileOf(r, reasoningProfile);
  function helperSettings() {
    const reasoning = reasoningFor();
    return { reasoning, reasoningProfile: profileFor(reasoning) };
  }

  let lastBranch = app.queryBranch;
  $effect(() => {
    const next = draftKey(ds, app.queryBranch, draftOwner);
    if (next !== scopeKey) {
      untrack(() => {
        const restored = readDrafts(next);
        const sameDataset = scopeKey === draftKey(ds, lastBranch, draftOwner);
        if (sameDataset) {
          // Reloading drafts replaces the tab objects. Retire their pending reads
          // before a restored tab can reuse an id, keeping the last completed rows.
          for (const { id } of tabs) {
            const pending = outcomes[id];
            if (!pending?.pendingRead) continue;
            claim(id);
            pending.controller?.abort();
            if (lastShown[id]) outcomes[id] = lastShown[id];
            else delete outcomes[id];
          }
        } else {
          for (const id of Object.keys(outcomes)) {
            claim(id);
            outcomes[id]?.controller?.abort();
            outcomes[id]?.baseFrom?.serverDiff?.controller?.abort();
            comparisons[id]?.controller.abort();
            delete lastShown[id];
          }
          outcomes = {};
          reasoningSnapshots = {};
          // A history navigation already supplied the destination's comparison.
          // A direct dataset switch must discard the previous dataset's selectors.
          if (page.url.searchParams.get('ds') !== ds) {
            compare = false;
            timeFrom = timeAgainst = '';
          }
        }
        // Restored tabs can reuse an id from another branch. Bindings belong to the old tab.
        forms = {};
        const id = sameDataset ? activeId : newId();
        tabs = restored.tabs.length
          ? restored.tabs
          : [{ id, title: 'Query 1', query: DEFAULT_QUERY }];
        activeId = restored.active || tabs[0].id;
        closed = restored.closed;
        scopeKey = next;
        lastBranch = app.queryBranch;
      });
    }
    save(next, { tabs, active: activeId, closed });
  });
  $effect(() => {
    save(STORE_KEY, {
      limit,
      editorH,
    });
  });

  // --- saved (stored) queries ------------------------------------------------------

  /** The dataset's stored queries (`/$/queries/{ds}`), without their text. */
  let savedList = $state<api.StoredQuery[]>([]);
  let savedError = $state<string | null>(null);
  /** Full definitions by `ds/name`. */
  let storedDefs = $state<Record<string, api.StoredQuery>>({});
  /** The parameter form of each tab opened from a stored query. */
  let forms = $state<Record<string, Record<string, FormValue>>>({});
  const canAdmin = $derived(!!auth.who && !auth.error && !!ds && auth.can(ds, 'admin'));

  async function loadSaved(name: string, signal: AbortSignal) {
    try {
      const list = await api.storedQueries(name, signal);
      if (!signal.aborted && ds === name) {
        savedList = list;
        savedError = null;
      }
    } catch (e) {
      if (!signal.aborted && ds === name) {
        savedList = [];
        // servers without stored queries answer 404
        savedError = e instanceof api.ApiError && e.status === 404 ? null : api.errorMessage(e);
      }
    }
  }
  $effect(() => {
    const name = ds;
    void app.libraryVersion;
    savedList = [];
    savedError = null;
    if (!name) return;
    const ctl = new AbortController();
    void loadSaved(name, ctl.signal);
    return () => ctl.abort();
  });

  /** The definition behind the active tab, when it was opened from a stored query. */
  const activeStored = $derived(
    ds && active.stored ? storedDefs[`${ds}/${active.stored}`] : undefined,
  );
  $effect(() => {
    const name = ds;
    const stored = active.stored;
    const tab = active;
    if (!name || !stored || storedDefs[`${name}/${stored}`]) return;
    const ctl = new AbortController();
    api.storedQuery(name, stored, { signal: ctl.signal }).then(
      (d) => {
        if (!ctl.signal.aborted && active === tab && tab.stored === stored && ds === name)
          storedDefs[`${name}/${stored}`] ??= d;
      },
      () => {},
    );
    return () => ctl.abort();
  });

  // a tab whose definition is known gets its parameter form
  $effect(() => {
    const d = activeStored;
    if (d && !forms[activeId]) forms[activeId] = formDefaults(d.parameters);
  });

  const savedReads = new LatestRun();
  async function openSaved(item: api.StoredQuery) {
    savedOpen = false;
    if (!ds) return;
    const owns = savedReads.claim('open');
    const draft = captureDraft();
    const current = () => owns() && isCurrentDraft(draft);
    try {
      const d = await api.storedQuery(ds, item.name, { signal: savedReads.signal('open') });
      if (!current()) return;
      storedDefs[`${ds}/${item.name}`] = d;
      const cur = active;
      if (!cur.query.trim() || cur.query === DEFAULT_QUERY) {
        cur.query = d.query ?? '';
        cur.title = item.name;
        cur.stored = item.name;
      } else {
        addTab(d.query ?? '', item.name);
        active.stored = item.name;
      }
      forms[activeId] = formDefaults(d.parameters);
    } catch (e) {
      if (current()) toasts.error(`Could not open the saved query ${item.name}`, e);
    }
  }

  type RunSource = 'editor' | 'saved';
  const paletteSource = $derived(activeStored ? 'saved' : 'editor');
  const savedKind = $derived(
    activeStored?.kind ?? queryKind(activeStored?.query ?? '') ?? 'SELECT',
  );
  const mayWrite = (name: string) => auth.can(name, 'write');

  function canRun(source: RunSource) {
    if (!ds || (outcome?.status === 'running' && outcome.controller)) return false;
    if (preparingCurrent) return false;
    return source === 'saved'
      ? !!activeStored && savedKind !== 'UPDATE'
      : kind !== 'UPDATE' || mayWrite(ds);
  }

  function runCommand(source: RunSource) {
    if (!canRun(source)) return;
    if (source === 'saved') runSaved();
    else void run('editor');
  }

  function runKey(e: KeyboardEvent, source: RunSource) {
    if (e.key !== 'Enter' || e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
    e.preventDefault();
    e.stopPropagation();
    if (
      e.repeat ||
      e.altKey ||
      e.shiftKey ||
      (e.ctrlKey && e.metaKey) ||
      (source === 'editor' && (isMac ? e.ctrlKey : e.metaKey)) ||
      e.target !== document.activeElement ||
      launcher.open ||
      hasOpenModal()
    )
      return;
    runCommand(source);
  }

  function runSaved() {
    const d = activeStored;
    // History also calls this while a read is in flight. A saved update must
    // never fall through to the editor's /update request with the draft text.
    if (!d || savedKind === 'UPDATE') return;
    const { values, missing } = runValues(d.parameters, forms[activeId] ?? {});
    if (missing.length) {
      toasts.push('error', 'Fill in the required parameters', missing.join(', '));
      return;
    }
    void run({
      name: d.name,
      version: d.version.version,
      digest: d.version.digest,
      query: d.query,
      kind: savedKind,
      values,
    });
  }

  async function deleteSaved() {
    const d = activeStored;
    if (!ds || !d) return;
    if (
      !confirmWrite(`Delete the saved query ${d.name} from /${ds}? This also deletes its versions.`)
    )
      return;
    try {
      const name = ds;
      await api.deleteStoredQuery(name, d.name);
      app.libraryVersion++;
      if (ds !== name) return;
      delete storedDefs[`${ds}/${d.name}`];
      for (const t of tabs) if (t.stored === d.name) t.stored = undefined;
      toasts.push('success', `Deleted ${d.name}`);
    } catch (e) {
      toasts.error('Could not delete the saved query', e);
    }
  }

  // the save dialog
  let saveOpen = $state(false);
  function beginSave(name: string) {
    const draft = captureDraft();
    const owns = savedReads.claim('save');
    return { name, draft, current: () => owns() && ds === name && isCurrentDraft(draft) };
  }
  let saveTarget = $state.raw<ReturnType<typeof beginSave>>();
  $effect(() => {
    if (saveOpen && !saveTarget?.current()) saveOpen = false;
  });
  let saveName = $state('');
  let saveDescription = $state('');
  let saveRows = $state<(ParamRow & { use: boolean })[]>([]);
  let saving = $state(false);
  /**
   * Save as example: the question stored with the query, the parameters proposed for its
   * constant entities, the text they are replaced in, and the suggestion being promoted.
   */
  let example = $state<{
    question: string;
    base: string;
    prefixes: Record<string, string>;
    proposals: (Proposal & { use: boolean })[];
    suggestion?: string;
  } | null>(null);
  const exampleRows = $derived(
    (example?.proposals ?? [])
      .filter((p) => p.use)
      .map((p) => ({
        name: p.name,
        type: 'iri' as const,
        default: p.iri,
        description: p.label ?? p.term,
      })),
  );
  const saveIssues = $derived(
    saveProblems(saveName, [...saveRows.filter((r) => r.use), ...exampleRows]),
  );

  function openSave() {
    if (!ds) return;
    saveTarget = beginSave(ds);
    savedOpen = false;
    example = null;
    const d = activeStored;
    saveName = active.stored ?? '';
    saveDescription = d?.description ?? '';
    saveRows = queryVariables(active.query).map((v) => {
      const p = d?.parameters?.[v];
      return {
        name: v,
        use: !!p,
        type: p?.type ?? 'string',
        default: p?.default == null ? '' : String(p.default),
        description: p?.description ?? '',
      };
    });
    saveOpen = true;
  }

  /**
   * Open the save dialog for a question and its query (§4.6): the question as the first
   * example question, the explanation as the description, and a parameter proposed for
   * each constant entity with a type, bound to that entity by default.
   */
  async function openSaveExample(
    src: { question: string; query: string; explanation?: string },
    known?: askApi.CheckResult,
    suggestion?: string,
  ) {
    savedOpen = false;
    const name = ds;
    if (!name) return;
    const owner = beginSave(name);
    let checked = known?.terms ? known : undefined;
    if (!checked) {
      try {
        checked = await askApi.checkQuery(onBranch(name, branch), src.query, {
          terms: true,
          ...helperSettings(),
          signal: savedReads.signal('save'),
        });
      } catch {
        // without terms nothing is proposed, and the dialog still opens
      }
    }
    if (!owner.current()) return;
    saveTarget = owner;
    const prefixes = { ...app.prefixes(name), ...(checked?.prefixes ?? {}) };
    example = {
      question: src.question,
      base: src.query,
      prefixes,
      proposals: proposeParameters(src.query, checked?.terms, prefixes).map((p) => ({
        ...p,
        use: true,
      })),
      suggestion,
    };
    saveName = nameFromQuestion(src.question);
    saveDescription = src.explanation ?? '';
    saveRows = queryVariables(src.query).map((v) => ({
      name: v,
      use: false,
      type: 'string',
      default: '',
      description: '',
    }));
    saveOpen = true;
  }

  async function saveStored() {
    const owner = saveTarget;
    if (!owner?.current() || saving || saveIssues.length) return;
    const { name, draft } = owner;
    const title = saveName;
    saving = true;
    const ex = example;
    const rows = [...saveRows.filter((r) => r.use), ...exampleRows];
    const text = ex
      ? applyProposals(
          ex.base,
          ex.proposals.filter((p) => p.use),
          ex.prefixes,
        )
      : draft.text;
    const def = buildDefinition(text, saveDescription, rows, ex ? [ex.question] : []);
    try {
      const r = await api.putStoredQuery(name, title, def);
      app.libraryVersion++;
      if (owner.current()) {
        storedDefs[`${name}/${title}`] = r;
        if (!ex) {
          active.stored = title;
          forms[activeId] = formDefaults(r.parameters);
        }
        saveOpen = false;
        example = null;
        toasts.push(
          'success',
          r.changed ? `Saved ${title} (version ${r.version.version})` : `${title} is unchanged`,
        );
      }
      if (ex?.suggestion) {
        try {
          await askApi.deleteSuggestion(name, ex.suggestion);
        } catch (e) {
          toasts.error('The query is saved, but the suggestion could not be removed', e);
        }
        if (ds === name) void loadSuggestions(name);
      }
    } catch (e) {
      if (e instanceof api.ApiError && e.status === 403)
        toasts.push('error', 'Saving a query needs admin access', e.message);
      else toasts.error('Could not save the query', e);
    } finally {
      saving = false;
    }
  }

  $effect(() => {
    if (ds) {
      void app.loadPrefixes(ds);
      void app.loadVocab(ds);
    }
  });

  // --- questions (C18) ------------------------------------------------------------

  /** Suggested examples, listed for dataset admins only. */
  let suggestionList = $state<askApi.Suggestion[]>([]);
  let suggestionsError = $state<string | null>(null);

  // Suggestions belong to the dataset's library, independently of the editor draft.
  const suggestionReads = new LatestRun();
  async function loadSuggestions(name: string) {
    const owns = suggestionReads.claim('suggestions');
    try {
      const list = await askApi.suggestions(name, suggestionReads.signal('suggestions'));
      if (owns() && ds === name) {
        suggestionList = list;
        suggestionsError = null;
      }
    } catch (e) {
      if (owns() && ds === name) {
        suggestionList = [];
        suggestionsError =
          e instanceof api.ApiError && e.status === 404 ? null : api.errorMessage(e);
      }
    }
  }
  $effect(() => {
    const name = ds;
    suggestionList = [];
    if (name && savedOpen && canAdmin) void loadSuggestions(name);
    return () => suggestionReads.abortAll();
  });

  async function dismissSuggestion(s: askApi.Suggestion) {
    if (!ds) return;
    try {
      await askApi.deleteSuggestion(ds, s.id);
      suggestionList = suggestionList.filter((x) => x.id !== s.id);
      toasts.push('success', 'Dismissed the suggestion');
    } catch (e) {
      toasts.error('Could not dismiss the suggestion', e);
    }
  }

  async function suggestExample() {
    const q = active.ask;
    if (!ds || !q?.question) return;
    try {
      await askApi.suggestExample(ds, {
        question: q.question,
        query: active.query,
        ...(q.explanation ? { explanation: q.explanation } : {}),
      });
      toasts.push(
        'success',
        'Suggested as an example',
        `An admin of /${ds} can turn it into a saved query.`,
      );
    } catch (e) {
      toasts.error('Could not suggest the example', e);
    }
  }

  /** The signed-in principal, which keys the local Asked history. */
  const principal = $derived(auth.enabled ? (auth.who?.principal.name ?? null) : null);
  /** The questions asked in this browser for the dataset, newest first. */
  let askedList = $state<Asked[]>([]);
  $effect(() => {
    if (savedOpen && ds) askedList = loadAsked(ds, principal);
  });

  function remember(name: string, q: TabQuestion, query: string) {
    if (!q.question) return;
    askedList = rememberAsked(name, principal, {
      question: q.question,
      query,
      ...(q.explanation ? { explanation: q.explanation } : {}),
      ...(q.assumptions?.length ? { assumptions: q.assumptions } : {}),
      at: new Date().toISOString(),
    });
  }

  /** Open a question with its query in a new tab. */
  function openQuestion(q: TabQuestion, query: string) {
    addTab(query, q.question ? questionTitle(q.question) : undefined);
    active.ask = q;
  }

  function openAsked(a: Asked) {
    savedOpen = false;
    openQuestion(
      {
        question: a.question,
        explanation: a.explanation,
        assumptions: a.assumptions,
        original: a.query,
      },
      a.query,
    );
  }

  // --- asking the server (C18 Phase 2) ----------------------------------------------

  /** What the server says about asking this dataset; null without an assistant. */
  let assistant = $state<askApi.AssistantStatus | null>(null);
  $effect(() => {
    const name = ds;
    assistant = null;
    if (!name) return;
    const ctl = new AbortController();
    askApi
      .assistantSettings(name, ctl.signal)
      .then((s) => {
        if (!ctl.signal.aborted && ds === name) assistant = s?.status ?? null;
      })
      .catch(() => {});
    return () => ctl.abort();
  });
  const canAsk = $derived(!!assistant?.ask);
  const draftModel = $derived(
    assistant?.draft?.length
      ? `${assistant.draft[0].provider} · ${assistant.draft[0].model}`
      : null,
  );

  let askPrefs = $state<AskPrefs>(loadAskPrefs(null));
  let prefsFor: string | null | undefined = undefined;
  $effect(() => {
    const who = principal;
    if (who === prefsFor) return;
    prefsFor = who;
    askPrefs = loadAskPrefs(who);
  });
  $effect(() => {
    // the run mode is the Ask thread's, which saves it
    const collapsed = askPrefs.summaryCollapsed;
    untrack(() =>
      saveAskPrefs(prefsFor, { ...loadAskPrefs(prefsFor), summaryCollapsed: collapsed }),
    );
  });

  /** The ask in progress: its tab, the step the server is on, and Stop. */
  let asking = $state<{ tabId: string; step: string; controller: AbortController } | null>(null);
  /** The row under the pointer and the row a citation chose (0-based). */
  let hoverRow = $state<number | null>(null);
  let highlight = $state<{ row: number } | null>(null);

  type AskOpts = {
    question: string;
    tabId?: string;
    context?: Turn[];
    clarification?: { id: string; value: string };
    tryHarder?: string;
    query?: string;
    run?: boolean;
    /** answer from the data or from community reports (C22 §2.4) */
    mode?: askApi.AskMode;
  };

  /** What an ask carries from this page: its state, branch, reasoning and row limit. */
  function askExtras(): Partial<askApi.AskRequest> | null {
    const name = ds;
    if (!name) return null;
    let at: string | undefined;
    try {
      at = normalizeAt(app.queryAt) ?? undefined;
    } catch (e) {
      toasts.push('error', 'Invalid At', (e as Error).message);
      return null;
    }

    return {
      ...(at ? { at } : {}),
      ...(branch ? { branch } : {}),
      ...helperSettings(),
      maxRows: limit,
    };
  }

  /**
   * The tab an ask fills as its events arrive: without `tabId` a new tab, with it the tab
   * asked again, for a clarification, Try harder or Summarize again. `end` keeps the
   * question in this browser's Asked list when the server keeps no history.
   */
  function beginTab(o: AskOpts & { run: boolean; controller: AbortController }) {
    const name = ds;
    if (!name) return null;
    const submittedBranch = branch;
    const evidence = queryReasoningConfig;
    const at = (() => {
      try {
        return normalizeAt(app.queryAt) ?? undefined;
      } catch {
        return undefined;
      }
    })();
    asking?.controller.abort();
    let tabId = o.tabId;
    const context = o.context ?? [];
    if (!tabId) {
      addTab('', questionTitle(o.question));
      tabId = activeId;
    }
    const tab = tabs.find((t) => t.id === tabId);
    if (!tab) return null;
    tab.ask = {
      question: o.question,
      original: o.query ?? tab.ask?.original ?? '',
      ...(context.length ? { context } : {}),
    };
    if (!o.query) {
      outcomes[tabId]?.controller?.abort();
      delete outcomes[tabId];
      delete lastShown[tabId];
    }
    const run = o.run;
    const summary = !!assistant?.summary;
    asking = { tabId, step: FIRST_STEP, controller: o.controller };
    // the state proxy, so that a later ask can tell it is no longer this one
    const mine = asking;
    const claimed = claim(tabId);
    const submittedAt = app.queryAt;
    const owns = () =>
      claimed() &&
      ds === name &&
      branch === submittedBranch &&
      app.queryAt === submittedAt &&
      tabs.find((x) => x.id === tabId) === tab;
    let diagnosis: askApi.Diagnosis | undefined;
    const started = performance.now();
    const { reasoning, reasoningProfile } = helperSettings();
    const id = tabId;
    const t = () => tabs.find((x) => x.id === id);
    const q = () => t()?.ask;
    const setText = (text: string | undefined) => {
      const cur = t();
      if (!cur || text == null) return;
      cur.query = text;
      if (cur.ask) cur.ask.original = text;
    };
    const on = (e: askApi.AskEvent) => {
      if (asking !== mine || !owns() || o.controller.signal.aborted) return;
      const step = nextStep(e, { run, summary });
      if (step) mine.step = step;
      const a = q();
      if (!a) return;
      switch (e.event) {
        case 'draft':
          setText(e.data.query);
          a.explanation = e.data.explanation || a.explanation;
          a.assumptions = e.data.assumptions ?? a.assumptions;
          break;
        case 'clarify':
          a.clarify = e.data;
          break;
        case 'diagnosis':
          if (e.data.empty) diagnosis = e.data as askApi.Diagnosis;
          break;
        case 'result': {
          const r = e.data;
          setText(r.query);
          if (r.explanation) a.explanation = r.explanation;
          if (r.assumptions) a.assumptions = r.assumptions;
          a.graph = r.graph ?? null;
          if (r.results && owns()) {
            const res = r.results;
            const cols = graphColumns(r.graph, res.vars ?? []);
            const answerKey = turnKey();
            a.answered = { key: answerKey, commit: r.commit ?? res.meta?.commit, reasoning };
            outcomes[id] = {
              answerKey,
              status: 'done',
              ds: name,
              branch: submittedBranch,
              evidence,
              query: r.query,
              at,
              kind: res.queryType,
              result: res,
              view: cols ? 'graph' : defaultView(res),
              startedAt: started,
              elapsed: performance.now() - started,
              reasoning,
              reasoningProfile,
            };
            if (cols) gCols = cols;
            else autoPickColumns(res);
            if (!emptyPreview(res) && isEmptyResult(res)) {
              if (diagnosis) outcomes[id].diagnosis = { state: 'done', d: diagnosis };
              else if (r.query)
                void diagnose(
                  id,
                  started,
                  onBranch(name, submittedBranch),
                  r.query,
                  resultState(res) ?? at,
                  reasoning,
                );
            }
          }
          break;
        }
        case 'summary':
          a.summary = e.data;
          break;
        case 'global':
          a.mode = 'global';
          a.global = e.data;
          break;
        case 'usage':
          a.askId = e.data.askId;
          if (!a.global && e.data.outcome !== 'error') a.mode = 'local';
          a.usage = {
            outcome: e.data.outcome,
            askId: e.data.askId,
            answeredBy: e.data.answeredBy,
            steps: e.data.steps,
            escalations: e.data.escalations,
            tryHarder: e.data.tryHarder,
            smallModel: e.data.smallModel,
            notes: e.data.notes,
          };
          break;
        case 'error':
          a.failure = askFailure(e.data.code, e.data.message, e.data.resetAt);
          if (e.data.result?.query) setText(e.data.result.query);
          if (e.data.result?.explanation) a.explanation = e.data.result.explanation;
          break;
      }
    };
    const end = (e?: unknown) => {
      if (asking !== mine) return;
      if (!owns()) {
        asking = null;
        return;
      }
      const a = q();
      if (a && o.controller.signal.aborted) a.failure = 'Incomplete answer. Stopped.';
      if (e && a && !(e instanceof DOMException && e.name === 'AbortError')) {
        const err = e instanceof api.ApiError ? e : null;
        a.failure = askFailure(
          err?.code ?? '',
          err?.message ?? api.errorMessage(e),
          typeof err?.body?.resetAt === 'string' ? err.body.resetAt : undefined,
        );
      }
      if (asking === mine) asking = null;
      const cur = t();
      // the server keeps the question when the dataset has a history, else this browser does
      if (a && cur?.query.trim() && !a.clarify && !assistant?.historyDays)
        remember(name, a, cur.query);
    };
    return { on, end };
  }

  /** Ask the server again for a tab: a clarification, Try harder, another source or Summarize again. */
  async function ask(o: AskOpts) {
    const name = ds;
    const extras = askExtras();
    if (!name || !extras) return;
    const controller = new AbortController();
    const run = o.run ?? askThread.mode === 'run';
    const sink = beginTab({ ...o, run, controller });
    if (!sink) return;
    const context = o.context ?? [];
    let error: unknown;
    try {
      await askApi.askStream(
        name,
        {
          question: o.question,
          ...(context.length ? { context } : {}),
          ...(o.clarification ? { clarification: o.clarification } : {}),
          ...(o.tryHarder ? { tryHarder: o.tryHarder } : {}),
          ...(o.query ? { query: o.query } : {}),
          ...(o.mode ? { mode: o.mode } : {}),
          ...extras,
          run,
        },
        sink.on,
        controller.signal,
      );
    } catch (e) {
      error = e;
    } finally {
      sink.end(error);
    }
  }

  // The Ask thread docked beside the editor: each question it asks opens in a tab as the
  // Ask bar's did, and Open in Query and Save as query land here (C18 §6.2).
  onMount(() =>
    askThread.attach({
      extras: () => askExtras(),
      begin: (o) =>
        beginTab({
          question: o.question,
          context: o.context,
          run: o.run,
          controller: o.controller,
        }),
      open: (o) => openTurn(o),
    }),
  );
  useAskContext(() =>
    active.query.trim() && active.query !== DEFAULT_QUERY && kind !== 'UPDATE'
      ? {
          kind: 'query',
          label: 'the query in this tab',
          question: active.ask?.question,
          query: active.query,
        }
      : null,
  );

  /** A turn of the thread opened in a new tab, with its question, its rows when it has them, or its Save as example dialog. */
  function openTurn(o: {
    query: string;
    question: TabQuestion;
    save: boolean;
    result?: api.SparklesResult;
  }) {
    if (o.save) {
      void openSaveExample({
        question: o.question.question ?? '',
        query: o.query,
        explanation: o.question.explanation,
      });
      return;
    }
    addTab(o.query, questionTitle(o.question.question ?? 'Question'));
    active.ask = o.question;
    const name = ds;
    if (o.result && name) {
      const cols = graphColumns(o.question.graph, o.result.vars ?? []);
      outcomes[activeId] = {
        status: 'done',
        answerKey: o.question.answered?.key,
        ds: name,
        branch,
        at: app.queryAt || undefined,
        query: o.query,
        kind: o.result.queryType,
        result: o.result,
        view: cols ? 'graph' : defaultView(o.result),
        startedAt: performance.now(),
        elapsed: 0,
        // A restored answer without recorded settings has unknown reasoning.
      };
      if (cols) gCols = cols;
      else autoPickColumns(o.result);
    }
  }

  /** Answer a clarification: the same tab asks again with the choice. */
  function clarify(value: string) {
    const a = active.ask;
    if (!a?.question || !a.clarify) return;
    void ask({
      question: a.question,
      tabId: activeId,
      context: a.context,
      clarification: { id: a.clarify.id, value },
    });
  }

  function tryHarder() {
    const a = active.ask;
    if (!a?.question || !a.askId) return;
    void ask({ question: a.question, tabId: activeId, context: a.context, tryHarder: a.askId });
  }

  /** Ask the tab's question again, from the data or from the community reports. */
  function answerFrom(mode: 'local' | 'global') {
    const a = active.ask;
    if (!a?.question) return;
    void ask({ question: a.question, tabId: activeId, context: a.context, mode });
  }

  /** A new summary of the edited query's rows. */
  function summarizeAgain() {
    const a = active.ask;
    if (!a?.question || !active.query.trim()) return;
    void ask({ question: a.question, tabId: activeId, query: active.query, run: true });
  }

  async function sendFeedback(outcome: askApi.Feedback) {
    const a = active.ask;
    const name = ds;
    if (!a?.askId || !name) return;
    try {
      await askApi.askFeedback(name, a.askId, outcome);
      a.feedback = outcome;
    } catch (e) {
      toasts.error('Could not send the feedback', e);
    }
  }

  /** The cited sentence whose provenance chain shows. */
  let traced = $state.raw<CitationRequest | null>(null);

  // an edit clears the summary, which described the old query
  $effect(() => {
    const a = active.ask;
    if (a?.summary && active.query !== a.original) a.summary = undefined;
  });
  // a new result forgets the chosen row and the sentence traced in the old one
  $effect(() => {
    void outcome?.result;
    highlight = null;
    hoverRow = null;
    traced = null;
  });

  const answer = $derived(active.ask?.askId ? active.ask : undefined);
  const askedAnswer = $derived(answeredBy(answer?.usage));
  /** The result on screen is the one the answer was written from, not a later run's. */
  const answersResult = $derived(!!answer?.answered && outcome?.answerKey === answer.answered.key);
  const showSummary = $derived(
    !!answer?.summary &&
      answersResult &&
      !!outcome?.result &&
      outcome.view !== 'explain' &&
      outcome.status === 'done',
  );
  const citedRows = $derived(new Set((answer?.summary?.citations ?? []).map((n) => n - 1)));

  /** The commit the answer on screen read. */
  const answerCommit = $derived(
    answer?.answered?.commit ?? outcome?.result?.meta?.commit ?? commitOf(outcome?.at),
  );
  function trace(sentence: string, cites: number[], opener: HTMLElement) {
    if (!outcome) return;
    const commit = answerCommit;
    traced = rowCitation({
      sentence,
      cites,
      result: outcome.result,
      ds: outcome.ds,
      branch: outcome.branch,
      at: commit != null ? `commit:${commit}` : outcome.at || undefined,
      reasoning: recallReasoning({ reasoning: answer?.answered?.reasoning }),
      query: outcome.query,
      opener,
    });
  }

  function cite(row: number) {
    setView('table');
    highlight = { row: row - 1 };
  }

  /** The server's history of the caller's questions, when the dataset keeps one. */
  let serverAsked = $state<(Asked & { id: string })[] | null>(null);
  $effect(() => {
    const name = ds;
    if (!savedOpen || !name || !assistant || !assistant.historyDays) {
      serverAsked = null;
      return;
    }
    const ctl = new AbortController();
    askApi
      .askHistory(name, ctl.signal)
      .then((list) => {
        if (!ctl.signal.aborted && ds === name) serverAsked = askedFromRecords(list);
      })
      .catch(() => {
        if (!ctl.signal.aborted) serverAsked = null;
      });
    return () => ctl.abort();
  });

  /** The questions of this browser that the server's history does not hold. */
  const localAsked = $derived(
    askedList.filter(
      (a) => !serverAsked?.some((x) => x.question === a.question && x.query === a.query),
    ),
  );

  async function forgetAsked(id: string) {
    const name = ds;
    if (!name) return;
    try {
      await askApi.deleteAsk(name, id);
      serverAsked = serverAsked?.filter((a) => a.id !== id) ?? null;
    } catch (e) {
      toasts.error('Could not remove the question', e);
    }
  }

  // the check of a tab with a question: its terms, issues and estimated rows, refreshed a
  // moment after the query stops changing
  let checks = $state<Record<string, TabCheck>>({});
  let checking = $state<Record<string, boolean>>({});
  const checkSeq: Record<string, number> = {};

  async function runCheck(tabId: string, text: string, dsTarget: string, dsName: string) {
    const seq = (checkSeq[tabId] = (checkSeq[tabId] ?? 0) + 1);
    checking[tabId] = true;
    let at: string | undefined;
    try {
      at = normalizeAt(app.queryAt) ?? undefined;
    } catch {
      at = undefined;
    }
    let next: TabCheck;
    try {
      const result = await askApi.checkQuery(dsTarget, text, {
        terms: true,
        explain: true,
        ...helperSettings(),
        at,
      });
      next = { text, result };
    } catch (e) {
      next = { text, error: api.errorMessage(e) };
    }
    if (checkSeq[tabId] !== seq) return;
    checks[tabId] = next;
    checking[tabId] = false;
  }

  $effect(() => {
    const t = active;
    const q = t.ask;
    const text = t.query;
    const name = ds;
    const dsTarget = target;
    if (!hasQuestion(q) || !name || !dsTarget || !text.trim()) return;
    const prev = untrack(() => checks[t.id]);
    if (prev?.text === text) return;
    const timer = setTimeout(() => void runCheck(t.id, text, dsTarget, name), prev ? 1200 : 0);
    return () => clearTimeout(timer);
  });

  /** A refusal of a handoff link, shown until dismissed. */
  let linkNotice = $state<string | null>(null);

  /** Open a handoff link's payload (`#ask=`): re-check it, never run it. */
  async function openHandoff(h: Handoff) {
    const name = h.dataset;
    const draft = captureDraft();
    const owns = savedReads.claim('handoff');
    const current = () => owns() && isCurrentDraft(draft);
    const q: TabQuestion = {
      question: h.question,
      explanation: h.explanation,
      assumptions: h.assumptions,
      original: h.query,
    };
    // an update never reaches the editor, whatever the server says about it
    if (queryKind(h.query) === 'UPDATE') {
      refuseLink();
      return;
    }
    let check: TabCheck;
    try {
      const result = await askApi.checkQuery(onBranch(name, h.branch), h.query, {
        signal: savedReads.signal('handoff'),
        terms: true,
        explain: true,
        ...helperSettings(),
        ...(h.atCommit != null ? { atCommit: h.atCommit } : {}),
      });
      if (!current()) return;
      if (isNotAQuery(result)) {
        refuseLink();
        return;
      }
      check = { text: h.query, result };
    } catch (e) {
      if (!current()) return;
      check = { text: h.query, error: api.errorMessage(e) };
    }
    openQuestion(q, h.query);
    checks[activeId] = check;
    remember(name, q, h.query);
  }

  function openLink(link: Handoff | Error) {
    const url = address();
    url.hash = '';
    replaceAddress(url);
    if (link instanceof Error) linkNotice = link.message;
    else void openHandoff(link);
  }

  function refuseLink() {
    linkNotice = UPDATE_REFUSAL;
    addTab('', 'Refused link');
  }

  function newId() {
    return Math.random().toString(36).slice(2, 10);
  }

  // The page owns the selectors even when History is hidden. The slider owns
  // only transient motion, which must not follow a tab switch or a rollback.
  function restoreHistory(selection?: TimeChange) {
    slider?.resetMotion();
    if (!selection) return;
    app.queryAt = selection.at;
    compare = timeOpen && selection.compare;
    timeFrom = compare ? selection.from : '';
    timeAgainst = compare ? selection.against : '';
  }

  function reportRefusal(failure: TimeFailure) {
    if (target && (failure.seq != null || (failure.head != null && failure.readable)))
      unavailable[activeId] = { target, failure };
    toasts.push('error', failure.title, failure.detail);
  }

  function selectTab(id: string) {
    if (id === activeId) return;
    activeId = id;
    const o = outcomes[id];
    const matches = o && (o.pendingRead?.target ?? onBranch(o.ds, o.branch)) === target;
    restoreHistory(matches ? (o.pendingRead?.selection ?? o.selection) : undefined);
    if (o?.notice) {
      if (matches) reportRefusal(o.notice);
      delete o.notice;
    }
  }

  function addTab(query = '', title?: string) {
    const n = tabs.length + 1;
    const t = { id: newId(), title: title ?? `Query ${n}`, query };
    tabs.push(t);
    selectTab(t.id);
    queueMicrotask(() => editor?.focus());
  }

  function closeTab(id: string) {
    const i = tabs.findIndex((t) => t.id === id);
    if (i < 0) return;
    closed = closeDraft(closed, tabs[i]);
    delete forms[id];
    claim(id);
    delete reasoningSnapshots[id];
    comparisons[id]?.controller.abort();
    outcomes[id]?.baseFrom?.serverDiff?.controller?.abort();
    outcomes[id]?.controller?.abort();
    delete outcomes[id];
    delete lastShown[id];
    delete unavailable[id];
    delete checks[id];
    editor?.forget(id);
    tabs.splice(i, 1);
    if (!tabs.length) tabs.push({ id: newId(), title: 'Query 1', query: DEFAULT_QUERY });
    if (activeId === id) selectTab(tabs[Math.min(i, tabs.length - 1)].id);
  }

  function setQuery(q: string) {
    const t = tabs.find((x) => x.id === activeId);
    if (t) t.query = q;
  }

  // lint the active query a moment after it stops changing, in the browser when the
  // module is there, else through POST /$/lint; every new text, tab or setting drops the
  // answer of the lint before it
  const queryLinter = lintRunner<string>({
    delay: 400,
    run: async (text) => {
      if (!text.trim() || lintRefused) return [];
      try {
        return (await lintAny({ text, language: 'sparql' })).diagnostics;
      } catch (e) {
        if (e instanceof api.ApiError && [401, 403, 404].includes(e.status)) lintRefused = true;
        return [];
      }
    },
    show: (found) => {
      lintDiagnostics = found;
      editor?.setLint(found);
    },
  });

  $effect(() => {
    const text = active.query;
    void activeId;
    return queryLinter.schedule(lintOn && editor ? text : null);
  });

  /** Apply the lint's safe fixes, as one undoable change. */
  async function fixQuery() {
    formatMenuOpen = false;
    const ed = editor;
    if (!ed) return;
    const { text } = ed.snapshot();
    try {
      const r = await lintAny({ text, language: 'sparql', fix: true });
      if (r.text != null && r.text !== text) ed.replaceFormatted(r.text, null);
      toasts.push(
        'success',
        r.applied
          ? `Fixed ${r.applied} lint problem${r.applied === 1 ? '' : 's'}`
          : 'Nothing to fix',
      );
    } catch (e) {
      toasts.error('Fixing the query failed', e);
    }
  }

  function openExample(i: number) {
    savedOpen = false;
    const ex = EXAMPLES[i];
    const cur = active;
    if (!cur.query.trim() || cur.query === DEFAULT_QUERY) {
      cur.query = ex.query;
      cur.title = ex.title;
    } else addTab(ex.query, ex.title);
  }

  function defaultView(r: api.SparklesResult): View {
    if (r.queryType === 'CONSTRUCT' || r.queryType === 'DESCRIBE') return 'graph';
    return 'table';
  }

  // One editor serves all tabs. Even identical text in another tab or on another
  // branch must not inherit a pending format or run.
  const runContext = $derived({
    tab: active,
    target,
    at: app.queryAt,
    from: timeOpen && compare ? timeFrom : '',
    against: timeOpen && compare ? timeAgainst : '',
  });
  type Draft = { context: typeof runContext; text: string };
  const captureDraft = (): Draft => ({ context: runContext, text: active.query });
  const isCurrentDraft = (draft: Draft) =>
    draft.context === runContext && draft.text === active.query;
  // Retire the request as soon as its captured draft stops matching. Ignoring
  // the body alone would still let a late refusal interrupt the next run.
  $effect.pre(() => {
    void runContext;
    void active.query;
    return () => savedReads.abortAll();
  });
  let preparing = $state.raw<Draft>();
  const preparingCurrent = $derived(!!preparing && isCurrentDraft(preparing));
  onDestroy(() => (preparing = undefined));

  /** On Run, a formatting failure leaves the original draft eligible to run. */
  async function formatQuery(pending?: Draft) {
    const ed = editor;
    const draft = pending ?? captureDraft();
    if (!ed || formatting || !draft.text.trim() || ed.snapshot().text !== draft.text) return;
    const current = () =>
      editor === ed && isCurrentDraft(draft) && (!pending || preparing === pending);
    formatting = true;
    try {
      await formatEditor(
        {
          snapshot: ed.snapshot,
          replaceFormatted(text, cursor) {
            if (!current()) return;
            ed.replaceFormatted(text, cursor);
            // Only this formatter's own edit can change what this action executes.
            draft.text = text;
          },
        },
        formatAny,
      );
      if (current()) ed.showError(undefined);
    } catch (e) {
      if (pending || !current()) return;
      if (e instanceof api.ApiError && e.status === 400 && e.code === 'syntax') {
        ed.showError(e.line, e.column);
        toasts.push(
          'error',
          e.line != null
            ? `Cannot format: syntax error at line ${e.line}`
            : 'Cannot format: syntax error',
          e.message,
        );
      } else if (e instanceof api.ApiError && e.status === 422) {
        toasts.push('error', 'Could not format this query safely, so it was left unchanged');
      } else {
        toasts.error('Formatting failed', e);
      }
    } finally {
      formatting = false;
    }
  }

  // Latest Run/Explain per tab: a superseded execution must not touch the tab's outcome.
  const runs = new LatestRun();
  function claim(tabId: string) {
    if (preparing?.context.tab.id === tabId) preparing = undefined;
    if (outcomes[tabId]?.notice) delete outcomes[tabId].notice;
    explaining[tabId]?.abort();
    delete explaining[tabId];
    return runs.claim(tabId);
  }

  /** Add missing prefixes to the captured tab's text (only if the user has not edited it
   * in the meantime) and return the text to execute. */
  const withPrefixes = (tab: QTab, text: string, dsName: string) =>
    applyMissingPrefixes(tab, text, app.prefixes(dsName));

  type StoredRun = {
    query?: string;
    name: string;
    version: number;
    digest: string;
    kind: api.QueryType;
    values: Record<string, string>;
  };

  /** The text of a previewed update and the head it was previewed on. */
  type ReviewedUpdate = { text: string; revision: Revision };

  /** Make a previewed update while its branch is at the reviewed head. */
  async function commitUpdate(
    target: string,
    { text, revision }: ReviewedUpdate,
    signal: AbortSignal,
  ): Promise<api.UpdateResult> {
    const res = await applyUpdate(target, text, revision, undefined, signal);
    const body = (await res.clone().json()) as api.UpdateResult;
    const receipt = await confirmedReceipt(target, revision, res).catch(() => {
      throw new Error(
        'The update receipt could not be verified. Check the history before running it again.',
      );
    });
    return {
      inserted: body.inserted,
      deleted: body.deleted,
      operations: body.operations,
      timing: body.timing,
      receipt,
    };
  }

  let updatePreview = $state.raw<{
    context: typeof runContext;
    ds: string;
    target: string;
    opener: HTMLElement;
  } | null>(null);
  $effect(() => {
    // a preview belongs to one tab, branch and time
    if (updatePreview && updatePreview.context !== runContext) updatePreview = null;
  });

  async function reviewUpdate(name: string, target: string, signal: AbortSignal) {
    const tab = active;
    if (app.queryAt) throw new Error('Updates always apply to the head. Clear the At field.');
    await app.loadPrefixes(name);
    await auth.ensure();
    signal.throwIfAborted();
    // the preview runs the text that Commit sends
    withPrefixes(tab, tab.query, name);
    return branchRevision(target, signal);
  }

  async function run(source: 'editor' | 'history' | StoredRun, reviewed?: ReviewedUpdate) {
    const stored = typeof source === 'object' ? source : undefined;
    const write = source === 'editor' && kind === 'UPDATE';
    const tabId = activeId;
    const dsName = ds;
    if (!dsName) {
      toasts.push('error', 'Choose a dataset first', 'Create one on the Datasets page.');
      return;
    }
    const dsBranch = branch;
    const dsTarget = onBranch(dsName, dsBranch);
    const tab = active;
    const draft = captureDraft();
    const reasoning = reasoningFor(dsName);
    const reasoningProfile = profileFor(reasoning);
    const evidence = queryReasoningConfig;
    const runLimit = limit;
    const answer = tab.ask;
    const edited = answer && draft.text !== answer.original;
    const superseded = () =>
      preparing !== draft ||
      draft.context !== runContext ||
      ((write || kind === 'UPDATE') && !isCurrentDraft(draft));
    if (reviewed && draft.text !== reviewed.text) return;
    if (!stored && !reviewed) {
      // A cancelled preparation must not claim or abort an in-flight result.
      preparing = draft;
      try {
        if (formatOnRun) await formatQuery(draft);
        if (superseded()) return;
        await app.loadPrefixes(dsName);
        if (write) await auth.ensure();
        if (superseded()) return;
      } finally {
        if (preparing === draft) preparing = undefined;
      }
    }
    const text = stored || reviewed ? draft.text : withPrefixes(tab, draft.text, dsName);
    const k = stored?.kind ?? queryKind(text) ?? 'SELECT';
    if (k === 'UPDATE' && (!write || !mayWrite(dsName))) return;
    let at: string | undefined;
    try {
      at = normalizeAt(app.queryAt) ?? undefined;
    } catch (e) {
      toasts.push('error', 'Invalid At', (e as Error).message);
      return;
    }
    if (k === 'UPDATE' && at) {
      toasts.push('error', 'Updates always apply to the head', 'Clear the At field to run one.');
      return;
    }
    // compare mode reads the query at the left handle too, and marks what differs
    const against = timeOpen && compare ? timeAgainst : '';
    const compareOn =
      timeOpen && compare && (!!timeFrom || !!against) && k !== 'UPDATE' && k !== 'ASK';
    let fromAt: string | undefined;
    if (compareOn && !against) {
      try {
        fromAt = normalizeAt(timeFrom) ?? undefined;
      } catch (e) {
        toasts.push('error', 'Invalid From', (e as Error).message);
        return;
      }
    }
    const owns = claim(tabId);
    comparisons[tabId]?.controller.abort();
    outcomes[tabId]?.controller?.abort();
    editor?.showError(undefined);
    // Running an edited answer tells the server the answer was edited (§5.5).
    if (!stored && edited && answer?.askId && !answer.feedback) {
      answer.feedback = 'edited';
      void askApi.askFeedback(dsName, answer.askId, 'edited').catch(() => {});
    }
    // while the slider moves, the last state stays on screen until the next one has arrived
    const shown = lastShown[tabId];
    const historyRead = timeOpen && k !== 'UPDATE';
    const selection: TimeChange = {
      at: draft.context.at,
      from: compareOn && !against ? draft.context.from : '',
      compare: compareOn,
      against: compareOn ? against : '',
    };
    const keepShown =
      timeOpen && shown?.result && shown.ds === dsName && (historyRead || shown.branch === dsBranch)
        ? shown
        : undefined;
    const rollback = keepShown?.branch === dsBranch ? keepShown : undefined;
    const showingHistory = () => timeOpen && tabId === activeId;
    function restoreShown() {
      if (keepShown) outcomes[tabId] = keepShown;
      else delete outcomes[tabId];
    }
    // A newer handle can still be formatting or loading prefixes. Until it dispatches,
    // the old read owns this tab, but must neither publish rows nor move the new handle.
    function canFinish() {
      // A dispatched update still owns its receipt across a branch switch.
      // Closing a tab or changing datasets revokes ownership through claim().
      if (!owns()) return false;
      const selected = draft.context;
      if (
        k !== 'UPDATE' &&
        tabId === activeId &&
        (timeOpen || historyRead) &&
        (selected.target !== runContext.target ||
          selected.at !== runContext.at ||
          selected.from !== runContext.from ||
          selected.against !== runContext.against)
      ) {
        restoreShown();
        return false;
      }
      return true;
    }
    const controller = new AbortController();
    const prevView = outcomes[tabId]?.view;
    const prevKind = outcomes[tabId]?.result?.queryType;
    const started = performance.now();
    const live = k === 'UPDATE' ? undefined : new LiveRun(stored ? null : text);
    // Keep the completed read intact, including main's null branch and omitted
    // reasoning settings. Only the pending request owns the timer and Cancel.
    outcomes[tabId] = {
      ...(keepShown ?? {
        ds: dsName,
        branch: dsBranch,
        kind: k,
        startedAt: started,
        reasoning,
        reasoningProfile,
      }),
      status: 'running',
      // The ids of the read shown so far would follow a query that has ended.
      requestId: undefined,
      queryId: undefined,
      readEnded: undefined,
      selection: k === 'UPDATE' ? undefined : keepShown?.selection,
      pendingRead: k === 'UPDATE' ? undefined : { target: dsTarget, selection },
      runningSince: started,
      view: prevView ?? 'table',
      controller,
      live,
    };
    // Cancel must also retire an answer already queued by the transport. The
    // live plan's Stop action has its own settlement path below.
    const cancelled = () => {
      if (!live || live.stopping) return;
      live.close();
      if (!owns()) return;
      claim(tabId);
      restoreShown();
      if (rollback && historyRead && tabId === activeId && !slider?.previewing())
        restoreHistory(rollback.selection);
    };
    controller.signal.addEventListener('abort', cancelled, { once: true });
    try {
      if (k === 'UPDATE') {
        const result = reviewed
          ? await commitUpdate(dsTarget, reviewed, controller.signal)
          : await api.update(dsTarget, text, controller.signal);
        const ms = performance.now() - started;
        // the update was applied either way; only the outcome display is ownership-bound
        delete app.vocab[dsName];
        reasoningSnapshots = {};
        void app.refreshDatasets();
        if (!canFinish()) return;
        delete lastShown[tabId];
        outcomes[tabId] = {
          status: 'done',
          ds: dsName,
          branch: dsBranch,
          kind: k,
          updated: { ms, result },
          view: 'table',
          startedAt: started,
          elapsed: ms,
        };
        toasts.push(
          'success',
          result?.receipt && !result.receipt.committed
            ? 'Update applied, no change'
            : 'Update applied',
          result?.receipt
            ? `${dsTarget}: ${receiptSummary(result.receipt)} in ${fmtMs(ms)}`
            : result
              ? `${dsTarget}: +${fmtInt(result.inserted)} / −${fmtInt(result.deleted)} quads in ${fmtMs(ms)}`
              : `${dsTarget} in ${fmtMs(ms)}`,
        );
      } else {
        // Only settings known before these reads can describe the completed pair.
        const diffReasoning = serverDiffReasoning(reasoning, queryReasoningConfig);
        const opts = {
          send: runLimit,
          reasoning,
          reasoningProfile,
          at,
          signal: controller.signal,
        };
        const progress: Progress[] = [];
        const read = (o: api.QueryOptions, target = dsTarget) => {
          const i = progress.push({ rows: 0, bytes: 0 }) - 1;
          return api.queryWithReplay(target, stored ?? text, {
            ...o,
            // the live plan is of the main read alone
            progress: i === 0,
            onRequestId(id) {
              if (i !== 0) return;
              if (owns()) outcomes[tabId].requestId = id;
              live?.follow(id);
            },
            onQueryId(id) {
              if (i === 0 && owns()) outcomes[tabId].queryId = id;
            },
            preview: {
              rows: runLimit,
              bytes: RESULT_BYTES,
              progress(p) {
                if (!owns() || controller.signal.aborted) return;
                progress[i] = p;
                outcomes[tabId].progress = progress.reduce((a, b) => ({
                  rows: a.rows + b.rows,
                  bytes: a.bytes + b.bytes,
                }));
              },
            },
          });
        };
        // the left side is an earlier commit, or the head of another branch
        // The table takes the server's default, which streams the plans that are faster
        // as cursors, so a streamed answer cut at the row limit has no total. A
        // comparison runs both reads eagerly, since it compares whole results or counts.
        const execution: api.QueryOptions['execution'] = compareOn ? 'auto' : 'server';
        const [current, earlier] = await Promise.all([
          read({ ...opts, execution, receipt: true }).then((answer) => {
            // Its query has left the server's list, where another may hold its id.
            const pending = outcomes[tabId];
            if (owns() && pending?.controller === controller) pending.readEnded = true;
            return answer;
          }),
          compareOn
            ? against
              ? read({ ...opts, execution, at: undefined }, onBranch(dsName, against))
              : read({ ...opts, execution, at: fromAt })
            : Promise.resolve(undefined),
        ]);
        const { result, replay } = current;
        const identityConflict = current.identityConflict || earlier?.identityConflict;
        const base = identityConflict ? undefined : earlier?.result;
        const elapsed = performance.now() - started;
        if (!canFinish()) return;
        // Keep the user's chosen view only when re-running the same kind of query.
        const sameKind = prevKind === result.queryType;
        const keep =
          sameKind &&
          prevView &&
          prevView !== 'explain' &&
          (prevView !== 'graph' || result.queryType !== 'ASK') &&
          (prevView !== 'map' ||
            geoColumns(result.vars ?? [], result.rows ?? []).length > 0 ||
            entityColumns(result.vars ?? [], result.rows ?? []).length > 1);
        outcomes[tabId] = {
          status: 'done',
          ds: dsName,
          branch: dsBranch,
          kind: result.queryType,
          result,
          replay,
          identityConflict,
          answerConflict: current.identityConflict,
          execution,
          storedName: stored?.name,
          ...(base && base.queryType === result.queryType
            ? {
                base,
                diffReasoning: supportsServerDiff(diffReasoning, reasoningProfile, base, result)
                  ? diffReasoning
                  : undefined,
                baseFrom: against
                  ? { ds: onBranch(dsName, against), at: resultState(base) ?? '', against }
                  : {
                      ds: dsTarget,
                      at: resultState(base) ?? (readAt(base.at) || fromAt || 'head'),
                    },
              }
            : {}),
          view: live?.chosen ? 'plan' : keep ? prevView! : defaultView(result),
          startedAt: started,
          elapsed,
          reasoning,
          reasoningProfile,
          evidence,
          query: stored ? undefined : text,
          selection,
          at,
          limit: runLimit,
        };
        lastShown[tabId] = outcomes[tabId];
        const scope = comparisonScope(tabId, outcomes[tabId]);
        if (scope)
          recordReasoningSnapshot(
            scope,
            reasoning,
            reasoningProfile,
            result,
            result.meta.timing?.totalMs ?? elapsed,
          );
        autoPickColumns(result);
        // an empty result gets a diagnosis, after the result is on screen
        if (!stored && !emptyPreview(result) && isEmptyResult(result))
          void diagnose(tabId, started, dsTarget, text, resultState(result) ?? at, reasoning);
      }
    } catch (e) {
      controller.signal.removeEventListener('abort', cancelled);
      controller.abort();
      if (!canFinish()) return;
      if (live?.stopping && live.progress) {
        // The tree of a query that was stopped keeps its last counts. They can come after
        // the response failed, so the stream stays open for them a moment.
        await live.settled;
        if (!canFinish()) return;
        // the slider stays where it is, and a result it kept can come back
        if (showingHistory()) slider?.fail();
        if (!keepShown) delete lastShown[tabId];
        outcomes[tabId] = {
          status: 'done',
          ds: dsName,
          branch: dsBranch,
          kind: k,
          query: live.text ?? undefined,
          selection,
          view: 'plan',
          startedAt: started,
          elapsed: performance.now() - started,
          live,
        };
        return;
      }
      const current = tabId === activeId;
      const previewing = current && slider?.previewing();
      if (e instanceof DOMException && e.name === 'AbortError') {
        restoreShown();
        if (rollback && historyRead && current && !previewing) restoreHistory(rollback.selection);
        return;
      }
      // a state the server can no longer read: the handle goes back and the view keeps its state
      const gone = k !== 'UPDATE' && (historyRead || showingHistory()) ? timeFailure(e) : null;
      if (gone) {
        // A drag that has not emitted yet owns the preview, not the failed read.
        if (previewing) {
          restoreShown();
          return;
        }
        if (current) reportRefusal(gone);
        if (rollback) {
          restoreShown();
          if (current) restoreHistory(rollback.selection);
          else rollback.notice = gone;
          return;
        }
        // A visible refused link can fall back to head when its branch has no result to restore.
        if (showingHistory() && !stored && (selection.at || selection.compare)) {
          const head = { at: '', from: '', compare: false, against: '' };
          restoreShown();
          restoreHistory(head);
          onTimeChange(head);
          return;
        }
      }
      // A timeout owns the retry position, but cannot become a rollback position.
      if (showingHistory()) slider?.fail();
      if (!keepShown) delete lastShown[tabId];
      outcomes[tabId] = {
        status: 'error',
        ds: dsName,
        branch: dsBranch,
        kind: k,
        error: e as Error,
        savedErrorSource: stored && savedSource(stored),
        selection: k === 'UPDATE' ? undefined : selection,
        notice: !current && gone ? gone : undefined,
        view: 'table',
        startedAt: started,
        query: stored ? undefined : text,
      };
      if (
        !stored &&
        e instanceof api.ApiError &&
        e.line &&
        tabId === activeId &&
        active.query === text
      )
        editor?.showError(e.line, e.column);
    } finally {
      controller.signal.removeEventListener('abort', cancelled);
      live?.close();
    }
  }

  /** Ask the server why a query had no solutions (`/sparql/diagnose`), as the run asked. */
  async function diagnose(
    tabId: string,
    started: number,
    dsTarget: string,
    text: string,
    at: string | undefined,
    reasoning: api.Reasoning | undefined,
  ) {
    const mine = () => outcomes[tabId]?.startedAt === started && outcomes[tabId]?.status === 'done';
    if (!mine()) return;
    outcomes[tabId].diagnosis = { state: 'loading' };
    let next: EmptyDiagnosis;
    try {
      const d = await askApi.diagnoseQuery(dsTarget, text, {
        reasoning,
        reasoningProfile: outcomes[tabId].reasoningProfile,
        at,
      });
      next = { state: 'done', d };
    } catch {
      next = { state: 'error' };
    }
    if (mine()) outcomes[tabId].diagnosis = next;
  }

  async function runExplain() {
    const tabId = activeId,
      dsName = ds,
      dsBranch = branch;
    if (!dsName || kind === 'UPDATE') return;
    const tab = active,
      original = tab.query;
    const reasoning = reasoningFor(dsName);
    const evidence = queryReasoningConfig;
    const settings = { reasoning, reasoningProfile: profileFor(reasoning) };
    const owns = claim(tabId);
    const controller = new AbortController();
    explaining[tabId] = controller;
    const previous = outcomes[tabId];
    previous?.controller?.abort();
    const prev = previous?.status === 'running' ? lastShown[tabId] : previous;
    const startedAt = performance.now();
    const base: Outcome = {
      ...(prev?.result ? prev : { ds: dsName, branch: dsBranch, kind: 'EXPLAIN', startedAt }),
      status: 'running',
      runningSince: startedAt,
      view: 'explain',
      explain: undefined,
      explainQuery: original,
      explainError: undefined,
    };
    outcomes[tabId] = base;
    const restore = () => {
      if (prev) outcomes[tabId] = prev;
      else delete outcomes[tabId];
    };
    controller.signal.addEventListener(
      'abort',
      () => {
        if (owns()) {
          restore();
          delete explaining[tabId];
        }
      },
      { once: true },
    );
    let text = original;
    try {
      await app.loadPrefixes(dsName);
      if (!owns() || controller.signal.aborted) return;
      text = withPrefixes(tab, original, dsName);
      const ex = await api.explain(onBranch(dsName, dsBranch), text, {
        ...settings,
        signal: controller.signal,
      });
      if (!owns() || controller.signal.aborted) return;
      outcomes[tabId] = {
        ...outcomes[tabId],
        status: 'done',
        runningSince: undefined,
        explainQuery: text,
        explain: { ...ex, ...settings, evidence, ds: dsName, branch: dsBranch },
      };
    } catch (e) {
      if (!owns() || controller.signal.aborted) return;
      outcomes[tabId] = prev?.result
        ? { ...prev, explainError: { message: api.errorMessage(e), query: text } }
        : { ...base, status: 'error', error: e as Error, query: text };
      if (e instanceof api.ApiError && e.line && tabId === activeId && active.query === text)
        editor?.showError(e.line, e.column);
    } finally {
      if (owns()) {
        delete explaining[tabId];
      }
    }
  }

  function cancel() {
    outcome?.controller?.abort();
  }

  /** Stop the running query by its id and keep its plan with the last counts. */
  async function stopLive(how: 'stop' | 'explain') {
    const o = outcome;
    await o?.live?.stop(how);
    o?.controller?.abort();
  }

  function setView(v: View) {
    const o = outcomes[activeId];
    if (!o) return;
    if (o.status === 'running' && o.live) o.live.chosen = v === 'plan';
    o.view = v;
  }

  // --- linked views: the shared selection and the facets (U11) ----------------------

  // a new result starts with no selection, while switching between its views keeps it
  let selectionFor: unknown = null;
  $effect(() => {
    const r = outcome?.result ?? null;
    if (r !== selectionFor) {
      selectionFor = r;
      untrack(() => selection.clear());
    }
  });

  /** The result's variables, for the facets' set and the VALUES of Use in query. */
  const resultVars = $derived(
    outcome?.result?.queryType === 'SELECT' ? (outcome.result.vars ?? []) : [],
  );
  /** The variable whose column holds the most selected entities, else the first IRI column. */
  const selectionVar = $derived.by(() => {
    const r = outcome?.result;
    const vars = resultVars;
    if (!r || !vars.length) return '';
    const rows = r.rows ?? [];
    let best = '';
    let most = -1;
    vars.forEach((v, i) => {
      let n = 0;
      let iris = 0;
      for (const row of rows.slice(0, 2000)) {
        const t = row[i];
        if (t?.type === 'uri') {
          iris++;
          if (selection.has(toSparql(t))) n++;
        }
      }
      const score = n * 1e6 + iris;
      if (score > most) {
        most = score;
        best = v;
      }
    });
    return best;
  });
  // Use in query binds the column that holds the selection until the person picks another
  let useVar = $state('');
  let useVarPicked = $state(false);
  $effect(() => {
    const v = selectionVar;
    if (!selection.active) useVarPicked = false;
    if (!untrack(() => useVarPicked) || !resultVars.includes(untrack(() => useVar))) useVar = v;
  });
  let facetVar = $state('');
  /**
   * The facets' default column: the one with the most IRIs. It reads the result alone and
   * never the selection, since the selection the brushes make would otherwise move the
   * facets to another column and reset the brushes.
   */
  const facetDefault = $derived.by(() => {
    const r = outcome?.result;
    const vars = resultVars;
    if (!r || !vars.length) return '';
    const rows = (r.rows ?? []).slice(0, 2000);
    let best = vars[0];
    let most = -1;
    vars.forEach((v, i) => {
      const n = rows.filter((row) => row[i]?.type === 'uri').length;
      if (n > most) {
        most = n;
        best = v;
      }
    });
    return best;
  });
  const facetVarShown = $derived(resultVars.includes(facetVar) ? facetVar : facetDefault);
  const facetWithin = $derived(
    outcome?.view === 'facets' && outcome.query && facetVarShown
      ? { query: outcome.query, variable: facetVarShown }
      : null,
  );

  /**
   * What the WebGL view marks: the lens's pick and the shared selection together, so that
   * an active selection narrows the lens's marks rather than giving way to them.
   */
  const largeMarked = $derived.by(() => {
    if (!selection.active) return lensMarked ?? null;
    if (!lensMarked) return [...selection.ids];
    return lensMarked.filter((k) => selection.has(k));
  });

  // a node clicked in the WebGL view stops being its selection once the shared selection
  // changes without it, as after Clear or a brush
  let lastSelectionIds: ReadonlySet<string> | null = null;
  $effect(() => {
    const ids = selection.ids;
    if (ids === lastSelectionIds) return;
    lastSelectionIds = ids;
    untrack(() => {
      if (largeSelected && !ids.has(largeSelected)) largeSelected = null;
    });
  });

  /** The IRIs of the facets' column in the rows the result holds, which the brushes select. */
  const facetDrawn = $derived.by(() => {
    const r = outcome?.result;
    const i = resultVars.indexOf(facetVarShown);
    if (!r || i < 0) return null;
    const out = new Set<string>();
    for (const row of r.rows ?? []) {
      const t = row[i];
      if (t?.type === 'uri') out.add(toSparql(t));
    }
    return [...out];
  });

  /** The result entities every brush keeps become the selection the other views dim by. */
  function facetMatch(ids: Set<string> | null) {
    if (ids) selection.set(ids, 'the facets', { keepEmpty: true });
    else if (selection.source === 'the facets') selection.clear();
  }

  const parseNow = (t: string) =>
    patternNow(t) ?? {
      ok: false as const,
      code: 'unavailable',
      error: 'The browser module is not ready',
      line: 0,
      column: 0,
    };
  const parseStrict = (t: string) =>
    patternNow(t, true) ?? {
      ok: false as const,
      code: 'unavailable',
      error: 'The browser module is not ready',
      line: 0,
      column: 0,
    };

  /** Make U08 edits on the editor's text as one change, or say why not. */
  async function editQuery(
    make: (p: import('$lib/pattern').PatternOk, text: string) => AnyEdit[],
    done: string,
  ): Promise<boolean> {
    const text = editor?.snapshot().text ?? active.query;
    const tab = active.id;
    try {
      const first = await patternLocal(text);
      // the person may have typed or switched tabs while the parser loaded
      if (active.id !== tab || (editor?.snapshot().text ?? active.query) !== text)
        throw new Error('The query changed before the edit was applied. Try again');
      if (!first.ok) throw new Error(`The query does not parse: ${first.error}`);
      const changes = composeEdits(text, parseNow, parseStrict, make(first, text));
      if (!changes.length || !editor) return false;
      editor.applyPattern(changes);
      toasts.push('success', done);
      if (isPhone) phoneTab = 'text';
      return true;
    } catch (e) {
      toasts.push('error', 'The query was not changed', e instanceof Error ? e.message : String(e));
      return false;
    }
  }

  /** Apply to query: a triple and a FILTER per brush on the facets' variable. */
  function applyFacets(brushes: Brush[]) {
    const v = facetVarShown;
    if (!v) return;
    void editQuery(
      (p, text) => brushEdits(text, p, v, brushes, parseNow),
      `Added ${brushes.length === 1 ? 'the brush' : `${brushes.length} brushes`} to the query`,
    );
  }

  /** Use in query: the selected IRIs as `VALUES ?v { … }`, 1,000 at most. */
  function useSelection(ids: string[], v: string) {
    if (!v) return;
    const owner = activeId;
    const list = ids.slice(0, VALUES_CAP);
    const left = selection.size + selection.dropped - list.length;
    if (
      left > 0 &&
      !confirm(
        `Use only ${fmtInt(list.length)} IRIs? ${fmtInt(left)} selected entities will be left out. Undo reverses this edit.`,
      )
    )
      return;
    void editQuery(
      () => [{ kind: 'values-add', var: v, terms: list }],
      left
        ? `Added VALUES ?${v} with the first ${fmtInt(list.length)} entities, ${fmtInt(left)} left out`
        : `Added VALUES ?${v} with ${fmtInt(list.length)} ${list.length === 1 ? 'entity' : 'entities'}`,
    ).then((ok) => {
      if (ok && owner === activeId) selectionEdit = { tab: owner, text: active.query };
    });
  }
  let selectionEdit = $state<{ tab: string; text: string }>();

  function openIri(iri: string, mark?: Mark) {
    const o = outcome;
    const params = new URLSearchParams({ ds: o?.ds ?? ds ?? '', iri });
    const earlier = mark === 'removed' && o?.baseFrom;
    const br = earlier ? (earlier.against ?? o.branch) : o ? o.branch : branch;
    const at =
      earlier && o.base
        ? (resultState(o.base) ?? earlier.at)
        : o?.result
          ? (resultState(o.result) ?? o.at)
          : patternAt;
    if (br) params.set('branch', br);
    if (at) params.set('at', at);
    goto(`${resolve('/explore')}?${params}`);
  }

  // --- graph --------------------------------------------------------------

  function autoPickColumns(r: api.SparklesResult) {
    const vars = r.vars ?? [];
    if (r.queryType !== 'SELECT' || vars.length < 2) return;
    const find = (re: RegExp) => vars.find((v) => re.test(v)) ?? '';
    let s = find(/^(s|subj|subject|from|source|a|x)$/i);
    let p = find(/^(p|pred|predicate|property|rel|relation|edge)$/i);
    let o = find(/^(o|obj|object|to|target|b|y|value)$/i);
    if (!(s && o)) {
      if (vars.length === 3) [s, p, o] = vars;
      else if (vars.length >= 2) {
        s = vars[0];
        o = vars[1];
        p = '';
      }
    }
    gCols = { s, p, o };
  }

  const statements = $derived.by(() => {
    const r = outcome?.result;
    if (!r?.triples && !r?.quads) return null;
    return diffView && !isTooLarge(diffView) ? (diffView.rows as Quad[]) : statementRows(r);
  });
  const resultNoun = $derived(statements ? 'statement' : 'row');
  const graphNames = $derived([...new Set(statements?.map((row) => graphName(row[3])))]);
  /** The statements the Graph view draws, and in compare mode the change of each. */
  const graphData = $derived.by((): { triples: Triple[] | Quad[]; marks?: Mark[] } => {
    const r = outcome?.result;
    if (!r) return { triples: [] };
    const d = diffView && !isTooLarge(diffView) ? diffView : null;
    if (statements) {
      const filter = outcome?.graphFilter;
      if (!filter || !graphNames.includes(filter)) return { triples: statements, marks: d?.marks };
      const marks: Mark[] = [];
      const triples = statements.filter((row, i) => {
        if (graphName(row[3]) !== filter) return false;
        if (d) marks.push(d.marks[i]);
        return true;
      });
      return { triples, marks: d ? marks : undefined };
    }
    if (r.queryType !== 'SELECT' || !r.vars || !r.rows) return { triples: [] };
    const si = r.vars.indexOf(gCols.s);
    const pi = r.vars.indexOf(gCols.p);
    const oi = r.vars.indexOf(gCols.o);
    if (si < 0 || oi < 0) return { triples: [] };
    const out: Triple[] = [];
    const marks: Mark[] = [];
    const label: api.Term = { type: 'uri', value: `urn:var:${gCols.o}` };
    (d ? d.rows : r.rows).forEach((row, i) => {
      const s = row[si];
      const o = row[oi];
      const p = pi >= 0 ? row[pi] : label;
      if (s && o && p) {
        out.push([s, p, o]);
        if (d) marks.push(d.marks[i]);
      }
    });
    return d ? { triples: out, marks } : { triples: out };
  });
  const graphTriples = $derived(graphData.triples);

  // --- compare mode ----------------------------------------------------------------------

  /** Whether the results are compared: the slider is open with two handles and both reads arrived. */
  const comparing = $derived(timeOpen && compare && !!outcome?.base);
  /** A compared side's row count, which a streamed read that stopped does not know. */
  const rowCount = (n: number | null) => (n == null ? 'an unknown number of' : fmtInt(n));
  /** The two results as bags, or that they are too many to compare in the browser. */
  const diffView = $derived.by(() => {
    const o = outcome;
    if (!comparing || !o?.result || !o.base) return null;
    const r = o.result;
    const b = o.base;
    return compareResults(b, r);
  });
  /** The Map view draws both states in compare mode, the changed rows marked. */
  const mapDiff = $derived(diffView && !isTooLarge(diffView) ? diffView : null);
  const shownDiff = $derived(
    diffView && !isTooLarge(diffView) ? filterDiff(diffView, changeFilter) : null,
  );
  const filterCount = (f: ChangeFilter) =>
    !diffView || isTooLarge(diffView)
      ? 0
      : f === 'all'
        ? diffView.rows.length
        : f === 'added'
          ? diffView.added
          : f === 'removed'
            ? diffView.removed
            : diffView.unchanged;
  /** What the slider's live region says after a read. */
  const announce = $derived.by(() => {
    const o = outcome;
    if (!timeOpen || !o || o.status !== 'done' || !o.result) return '';
    const c = o.result.at?.commit ?? o.result.meta.commit;
    const label = c != null ? `Commit ${c}` : 'Head';
    if (diffView && !isTooLarge(diffView)) return rowAnnouncement(label, diffView, resultNoun);
    if (o.result.queryType === 'ASK') return label;
    const n = api.resultLength(o.result);
    return `${label}: ${n} ${resultNoun}${n === 1 ? '' : 's'}`;
  });

  // --- comparing on the server ---------------------------------------------------------

  type ServerDiffState = {
    status: 'running' | 'done' | 'error';
    controller?: AbortController;
    data?: api.SparqlDiff;
    error?: string;
  };
  const serverNow = $derived(
    comparing && outcome?.view !== 'explain' ? outcome?.baseFrom?.serverDiff : undefined,
  );
  const serverTable = $derived(
    serverNow?.status === 'done' && serverNow.data ? serverRows(serverNow.data) : null,
  );
  /**
   * The browser cannot compare the results (too many rows, or a read cut them) and the server
   * can: it runs the query text at both states, which a stored query or another branch has not.
   */
  const needsServer = $derived.by(() => {
    const o = outcome;
    if (
      !comparing ||
      o?.result?.queryType !== 'SELECT' ||
      !o.baseFrom?.at ||
      o.baseFrom.against ||
      !o.query
    )
      return false;
    return !!diffView && isTooLarge(diffView);
  });

  const pendingDiffs = new Set<AbortController>();
  async function compareOnServer() {
    const o = outcome;
    if (
      !needsServer ||
      o?.diffReasoning === undefined ||
      o.status !== 'done' ||
      o.view === 'explain' ||
      !o.query ||
      !o.result ||
      !o.baseFrom ||
      o.baseFrom.serverDiff?.status === 'running'
    )
      return;
    // Never read the live handles here. Explain may have interrupted their read.
    const pair = o.baseFrom;
    const controller = new AbortController();
    pendingDiffs.add(controller);
    pair.serverDiff = { status: 'running', controller };
    try {
      const data = await api.sparqlDiff(onBranch(o.ds, o.branch), {
        query: o.query,
        signal: controller.signal,
        limit: ROW_DIFF_LIMIT,
        from: pair.at,
        to: resultState(o.result) ?? o.at,
        reasoning: o.diffReasoning,
      });
      pair.serverDiff = { status: 'done', data };
    } catch (e) {
      if (controller.signal.aborted) {
        delete pair.serverDiff;
        return;
      }
      pair.serverDiff = { status: 'error', error: api.errorMessage(e) };
    } finally {
      pendingDiffs.delete(controller);
    }
  }

  function onTimeChange(c: TimeChange) {
    void c;
    if (!ds || !active.query.trim() || kind === 'UPDATE') return;
    if (active.stored) runSaved();
    else void run('history');
  }

  /** History is pressed: the bar opens, or closes and drops the comparison. */
  function toggleTime() {
    if (timeOpen) {
      // Hiding abandons an uncommitted drag. A refusal during that preview
      // may already have restored the rows without moving the dragged handle.
      if (
        slider?.previewing() &&
        outcome?.status === 'done' &&
        outcome.ds === ds &&
        outcome.branch === branch &&
        outcome.selection
      )
        app.queryAt = outcome.selection.at;
      timeOpen = false;
      compare = false;
      timeFrom = '';
      timeAgainst = '';
    } else {
      timeOpen = true;
    }
  }

  function closeTime() {
    if (timeOpen) toggleTime();
  }

  function readHistoryLink() {
    if (page.url.searchParams.has('validAt') || page.url.searchParams.has('validBetween')) return;
    if (!active.stored && kind !== 'UPDATE' && active.query.trim()) void run('history');
  }

  // the slider's state is in the address while the bar is open, so that a link reproduces it
  // the router takes a new address once the first navigation has finished
  let mounted = $state(false);
  function openSavedLink(name: string) {
    const url = address();
    if (url.searchParams.get('saved') !== name) return;
    url.searchParams.delete('saved');
    replaceAddress(url);
    void openSaved({ name } as api.StoredQuery);
  }
  // The access check can finish after the router has already called afterNavigate.
  onMount(() => {
    let current = true;
    void tick().then(() => {
      if (!current || mounted) return;
      mounted = true;
      const savedName = address().searchParams.get('saved');
      if (savedName) openSavedLink(savedName);
    });
    return () => {
      current = false;
    };
  });
  // The router reuses this page on Back, Forward and links to other query scopes.
  // Shallow changes from the controls below do not trigger afterNavigate.
  afterNavigate(({ from, to }) => {
    const first = !mounted;
    mounted = true;
    if (!to) return;
    // On Back, `to.url` is the address as the effect below last wrote it, which can already name
    // the dataset that was opened next. `page.url` is the address the page was opened with.
    const params = page.url.searchParams;
    const reused = from?.route.id === to.route.id;
    const incoming = reused && readScope();
    if (incoming) {
      const { link } = incoming;
      timeFrom = params.get('from') ?? '';
      timeAgainst = params.get('against') ?? '';
      compare = !!(timeFrom || timeAgainst);
      timeOpen = !!app.queryAt || compare;
      if (link) {
        void tick().then(() => openLink(link));
        return;
      }
    }
    // `saved` is used once. The address no longer has it after that, but `page.url` does.
    const savedName = to.url.searchParams.get('saved');
    if (!savedName) {
      if (incoming && timeOpen) void tick().then(readHistoryLink);
      return;
    }
    // Let the scope effect restore the destination tabs before capturing the draft.
    if (first || reused) void tick().then(() => openSavedLink(savedName));
  });
  $effect(() => {
    if (!mounted) return;
    const open = timeOpen;
    const at = app.queryAt;
    const from = timeFrom;
    const comparing = compare;
    const against = timeAgainst;
    const br = branch;
    const name = ds;
    untrack(() => {
      const current = address();
      const url = new URL(current);
      if (!open || !at || comparing || !temporalInputs(url.searchParams, target))
        clearTemporalInputs(url.searchParams);
      for (const k of ['ds', 'at', 'from', 'against', 'branch']) url.searchParams.delete(k);
      if (name || open) {
        if (name) url.searchParams.set('ds', name);
        if (at) url.searchParams.set('at', at);
        if (comparing && from) url.searchParams.set('from', from);
        if (comparing && against) url.searchParams.set('against', against);
        if (br) url.searchParams.set('branch', br);
      }
      if (url.href !== current.href) replaceAddress(url);
    });
  });

  /** The result's columns holding geometry literals (the Map view draws them). */
  const mapColumns = $derived(
    outcome?.result?.vars && outcome.result.rows
      ? geoColumns(outcome.result.vars, outcome.result.rows)
      : [],
  );

  /**
   * A result with two columns of entities and no geometry column gets a Map tab when some
   * of its entities have geometries (U11 section 2.2). One lookup of the first 200 of them
   * decides, run when the result arrives and not while the time slider is open.
   */
  let arcProbe = $state<{ rows: unknown; ok: boolean } | null>(null);
  $effect(() => {
    const r = outcome?.status === 'done' ? outcome.result : undefined;
    const target = outcome ? onBranch(outcome.ds, outcome.branch) : '';
    const vars = r?.vars;
    const rows = r?.rows;
    // not while the time slider reads state after state: the lookup would be one more read of each
    if (!r || !vars || !rows || mapColumns.length || timeOpen) return;
    const cols = entityColumns(vars, rows);
    if (cols.length < 2) return;
    const at = resultState(r) ?? (readAt(r.at) || outcome?.at);
    const iris: string[] = [];
    const idx = cols.map((c) => vars.indexOf(c));
    for (const row of rows) {
      for (const i of idx) {
        const t = row[i];
        if (t?.type === 'uri' && iris.length < 200) iris.push(t.value);
      }
      if (iris.length >= 200) break;
    }
    const ctl = new AbortController();
    arcProbe = { rows, ok: false };
    locateEntities(iris, {
      run: (sparql, limit) => api.select(target, sparql, { at, send: limit, signal: ctl.signal }),
      convert: async (batch) => (await api.geoConvert(batch, ctl.signal)).results,
      signal: ctl.signal,
    })
      .then((found) => {
        if (!ctl.signal.aborted) arcProbe = { rows, ok: found.found.size > 0 };
      })
      .catch(() => {});
    return () => ctl.abort();
  });
  const hasMap = $derived(
    mapColumns.length > 0 || (!!arcProbe?.ok && arcProbe.rows === outcome?.result?.rows),
  );

  const graph = $derived(
    outcome?.view === 'graph'
      ? triplesToGraph(graphTriples, prefixes, {
          hideTypes,
          hideLiterals,
          maxNodes,
          marks: graphData.marks,
        })
      : { nodes: [], edges: [], truncated: false, totalNodes: 0 },
  );
  const choice = $derived(
    chooseRenderer(graph.nodes.length, rendererOverride, webglOk && !webglReason),
  );
  /** The graph Cytoscape draws: at most CANVAS_MAX nodes. */
  const canvasGraph = $derived(
    choice.renderer === 'cytoscape' && graph.nodes.length > CANVAS_MAX
      ? triplesToGraph(graphTriples, prefixes, {
          hideTypes,
          hideLiterals,
          maxNodes: CANVAS_MAX,
          marks: graphData.marks,
        })
      : graph,
  );
  const activeRuleBadge = $derived(
    outcome?.reasoningProfile ??
      outcome?.evidence?.profile ??
      (outcome?.result?.derivation?.mode ? outcome.result.derivation.mode : undefined),
  );
  const sameAsGraph = $derived.by(() => {
    const baseNodes = pathGraph?.nodes ?? canvasGraph.nodes;
    const baseEdges = (pathGraph?.edges ?? canvasGraph.edges).map((e) =>
      lenses.encoding.inferred.has(e.id) ? { ...e, inferred: true, ruleBadge: activeRuleBadge } : e,
    );
    return processSameAsGraph(baseNodes, baseEdges, collapseSameAs);
  });

  function openWhyGraphEdge(edgeId: string) {
    const edge = sameAsGraph.edges.find((e) => e.id === edgeId);
    if (!edge) return;
    const isInf = !!edge.inferred || lenses.encoding.inferred.has(edge.id);
    const sameAs = isSameAsPredicate(edge);
    if (!isInf && !sameAs) return;
    const t = edge.triple;
    if (sameAs) {
      const sTerm = t?.[0];
      const oTerm = t?.[2];
      const sIri = sTerm?.type === 'uri' ? sTerm.value : edge.source.replace(/^<|>$/g, '');
      const oIri = oTerm?.type === 'uri' ? oTerm.value : edge.target.replace(/^<|>$/g, '');
      const cluster = sameAsGraph.clusters.find(
        (c) => c.members.includes(edge.source) || c.members.includes(edge.target),
      );
      whyTarget = {
        kind: 'sameAs',
        subject: sIri,
        object: oIri,
        cluster: cluster?.members.map((m) => m.replace(/^<|>$/g, '')),
        past: !!outcome?.result?.at?.historical,
      };
      return;
    }
    if (!t) return;
    const [s, p, o] = t;
    whyTarget = {
      kind: 'triple',
      badge: activeRuleBadge ? `Inferred · ${activeRuleBadge}` : 'Inferred edge',
      triple: { s, p, o },
      past: !!outcome?.result?.at?.historical,
    };
  }
  const largeNodes: LNode[] = $derived.by(() => {
    if (choice.renderer !== 'webgl') return [];
    const colors = graphColors();
    return graph.nodes.map((n) => {
      const p = seed(n.id, undefined, 100 + Math.sqrt(graph.nodes.length) * 4);
      return {
        key: n.id,
        label: n.label,
        size: n.kind === 'literal' ? 2.5 : 3.5,
        color: colors[n.kind] ?? colors.iri,
        x: p.x,
        y: p.y,
      };
    });
  });
  const largeEdges = $derived(choice.renderer === 'webgl' ? graph.edges.map(queryEdge) : []);
  function graphColors(): Record<string, string> {
    const css = typeof document === 'undefined' ? null : getComputedStyle(document.documentElement);
    const v = (n: string, d: string) => css?.getPropertyValue(n).trim() || d;
    return {
      iri: v('--iri', '#2459c7'),
      literal: v('--literal', '#0b7d69'),
      bnode: v('--bnode', '#7d45c9'),
      triple: v('--text-2', '#525b6d'),
    };
  }
  const hasTypeEdges = $derived(
    graphTriples.some(([, p]) => p.type === 'uri' && p.value === RDF_TYPE),
  );

  // --- lenses (docs/specs/U10-canvas-lenses.md) ------------------------------------------

  const lenses = new Lenses();
  onDestroy(() => lenses.destroy());
  /** The drawn graph as a list, with a column per active lens. */
  let graphList = $state(false);
  /** The legend entry whose nodes are selected, and its nodes while it exists. */
  let lensPick = $state<string | null>(null);
  const lensMarked = $derived(entryIds(lenses.results, lensPick));
  /** The graph on the canvas: the WebGL view's or the canvas renderer's. */
  const drawnGraph = $derived(choice.renderer === 'webgl' ? graph : canvasGraph);

  // --- the path finder on the result graph (docs/specs/U09-path-finder.md, Phase 3) -------

  let pathsOpen = $state(false);
  let pathFrom = $state<Picked | null>(null);
  let pathTo = $state<Picked | null>(null);
  /** The path the graph highlights, null for every path. */
  let pathFocus = $state<number | null>(null);
  let pathOverlay = $state<PathOverlay | null>(null);
  let pathLabels = $state(new Map<string, string>());
  let pathPanel: PathPanel | undefined = $state();
  let largeView: LargeGraphView | undefined = $state();
  let pathMenu = $state<{ id: string; x: number; y: number } | null>(null);
  /** The result the paths were found for: a new result clears them. */
  let pathsFor: Outcome | undefined;
  $effect(() => {
    const o = outcome;
    if (o === pathsFor) return;
    pathsFor = o;
    untrack(() => {
      pathsOpen = false;
      pathOverlay = null;
      pathFocus = null;
      pathMenu = null;
    });
  });
  /**
   * The WebGL graph the paths were last shown or cleared on: while it is still the one
   * drawn, showing or clearing paths updates the picture in place, without a new layout.
   */
  let pathBase = $state.raw<LNode[] | null>(null);
  /**
   * Whether the WebGL view's layout of the drawn graph has settled: paths that arrive while
   * it still runs are drawn by a new layout, since there is no settled picture to keep.
   */
  let largeSettled = $state(false);
  $effect(() => {
    void largeNodes;
    largeSettled = false;
  });
  const pickedOf = (id: string | null): Picked | null => {
    // the nodes the paths added can start a search too
    const n = id ? (pathGraph?.nodes ?? drawnGraph.nodes).find((x) => x.id === id) : undefined;
    return n?.term && n.term.type === 'uri' ? { term: n.term, label: n.label } : null;
  };
  function openPaths(opts: { from?: string; to?: string } = {}) {
    if (opts.from) pathFrom = pickedOf(opts.from) ?? pathFrom;
    if (opts.to) pathTo = pickedOf(opts.to) ?? pathTo;
    // the selected node of the WebGL view starts the path
    if (!opts.from && !opts.to && !pathFrom) pathFrom = pickedOf(largeSelected);
    graphList = false;
    pathsOpen = true;
    pathMenu = null;
    queueMicrotask(() => pathPanel?.focus());
  }
  function closePaths() {
    pathBase = largeNodes;
    pathsOpen = false;
    pathOverlay = null;
    pathFocus = null;
  }
  function clearPaths() {
    pathBase = largeNodes;
    pathOverlay = null;
    pathFocus = null;
  }
  function showPaths(r: { paths: pf.FoundPath[]; labels: Map<string, string> } | null) {
    pathBase = largeNodes;
    pathFocus = null;
    if (!r) {
      pathOverlay = null;
      return;
    }
    pathLabels = r.labels;
    pathOverlay = pf.overlay(r.paths);
  }
  const pathLabel = (t: api.Term) =>
    t.type === 'uri'
      ? (pathLabels.get(t.value) ?? shortLabel(t.value, prefixes))
      : t.type === 'literal'
        ? String(t.value)
        : termKey(t);
  /** The drawn graph with the paths on it, for the renderer in use. */
  const pathGraph = $derived(
    pathOverlay
      ? mergePaths(drawnGraph.nodes, drawnGraph.edges, pathOverlay, pathLabel, (p) =>
          shortLabel(p, prefixes),
        )
      : null,
  );
  /**
   * The WebGL view's nodes and edges with the paths on them. The view places the nodes the
   * paths add between their neighbours already laid out, so the seed is only a fallback.
   */
  const largePathNodes: LNode[] = $derived.by(() => {
    if (!pathGraph || choice.renderer !== 'webgl') return largeNodes;
    const colors = graphColors();
    const known = new Map(largeNodes.map((n) => [n.key, n]));
    return pathGraph.nodes.map((n) => {
      const base = known.get(n.id);
      if (base) return n.paths ? { ...base, paths: n.paths } : base;
      const p = seed(n.id, undefined, 100);
      return {
        key: n.id,
        label: n.label,
        size: n.kind === 'literal' ? 2.5 : 3.5,
        color: colors[n.kind] ?? colors.iri,
        x: p.x,
        y: p.y,
        paths: n.paths,
      };
    });
  });
  const largePathEdges: LEdge[] = $derived(
    pathGraph && choice.renderer === 'webgl' ? pathGraph.edges.map(queryEdge) : largeEdges,
  );
  function fitPath(p: pf.FoundPath) {
    if (choice.renderer === 'webgl') largeView?.fitPath(p.n);
  }
  /** Shift+P opens the path finder, and while it is open the graph takes its keys too. */
  function onGraphKey(e: KeyboardEvent) {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const el = e.target as HTMLElement | null;
    if (el?.closest?.('input, select, textarea, .cm-editor, .gpaths')) return;
    if (matches(e, 'query.paths')) {
      e.preventDefault();
      openPaths();
      return;
    }
    if (!pathsOpen) return;
    const count = pathOverlay ? new Set(pathOverlay.edges.flatMap((x) => x.paths)).size : 0;
    if (/^[1-9]$/.test(e.key) && Number(e.key) <= count) {
      e.preventDefault();
      pathFocus = Number(e.key);
    } else if ((e.key === 'a' || e.key === 'A') && pathOverlay) {
      e.preventDefault();
      pathFocus = null;
    } else if (e.key === 'Escape') {
      e.preventDefault();
      if (pathMenu) pathMenu = null;
      else if (pathFocus != null) pathFocus = null;
      else closePaths();
    }
  }
  $effect(() => {
    const o = outcome;
    if (!o || o.view !== 'graph' || o.status !== 'done' || !o.result) return;
    const info = app.datasets.find((d) => d.name === o.ds);
    lenses.setInput({
      ds: onBranch(o.ds, o.branch),
      branch: o.branch,
      // the lenses read the state the result was read at, the head's commit included
      at: resultState(o.result),
      // only a result read with an At selector shows a past state
      past: !!o.result.at,
      epoch: o.startedAt,
      nodes: drawnGraph.nodes.map((n) => ({ id: n.id, term: n.term })),
      edges: drawnGraph.edges
        .filter((e) => e.change !== 'removed')
        .map((e) => ({ id: e.id, source: e.source, target: e.target, triple: e.triple })),
      reasoning:
        o.reasoning !== false &&
        !!(info?.reasoning || info?.rdfs || o.reasoning || o.result.derivation),
      readOptions: { reasoning: o.reasoning ?? undefined, reasoningProfile: o.reasoningProfile },
      // a result's triples need not be in the data, so they are read with reasoning too
      verify: true,
      label: (id) => drawnGraph.nodes.find((n) => n.id === id)?.label ?? id,
      short: (iri) => shortLabel(iri, prefixes),
    });
  });
  $effect(() => {
    void drawnGraph;
    lensPick = null;
  });
  const graphRows = $derived.by((): ListRow[] => {
    if (!graphList) return [];
    const size = lenses.results.size;
    const degree = new Map<string, number>();
    for (const e of drawnGraph.edges) {
      degree.set(e.source, (degree.get(e.source) ?? 0) + 1);
      degree.set(e.target, (degree.get(e.target) ?? 0) + 1);
    }
    const look = lenses.encoding.nodes;
    const pick = new Set(lensMarked ?? []);
    return drawnGraph.nodes.map((n) => {
      const v = size?.values.get(n.id);
      const c = look.get(n.id)?.colour;
      return {
        key: n.id,
        label: n.label,
        kind: n.kind === 'iri' ? 'resource' : n.kind,
        size: typeof v === 'number' ? v : -Infinity,
        degree: degree.get(n.id) ?? 0,
        color: nodeSwatch(n.kind, c),
        openable: n.kind === 'iri',
        marked: pick.has(n.id),
        title: [n.title ?? n.label, lensDescribe(n.id, lenses.results)].filter(Boolean).join('\n'),
      };
    });
  });

  /** The newest known commit of the result's dataset, which dates its read receipt. */
  const receiptHead = $derived(app.datasets.find((d) => d.name === outcome?.ds)?.head);

  // --- raw / downloads -------------------------------------------------------

  const rawJson = $derived.by(() => {
    const r = outcome?.result;
    if (!r || outcome?.view !== 'raw') return '';
    return JSON.stringify(resultPreview(r), null, 2);
  });

  let downloading = $state<string | null>(null);
  let downloadController = $state<AbortController>();
  let downloaded = $state(0);
  onDestroy(() => {
    runs.abortAll();
    for (const ctl of pendingDiffs) ctl.abort();
    downloadController?.abort();
    for (const job of Object.values(comparisons)) job.controller.abort();
    for (const ctl of Object.values(explaining)) ctl.abort();
    for (const o of Object.values(outcomes)) {
      o.controller?.abort();
      o.baseFrom?.serverDiff?.controller?.abort();
    }
  });

  async function download(fmt?: { label: string; accept: string; ext: string }) {
    const run = outcome;
    if (!run?.result || (fmt && !run.replay)) return;
    const title = active.title || 'results';
    const label = fmt?.label ?? 'received JSON';
    downloading = label;
    downloaded = 0;
    const ctl = (downloadController = new AbortController());
    try {
      const blob = fmt
        ? await run.replay!.download(fmt.accept, ctl.signal, (n) => (downloaded = n))
        : new Blob([JSON.stringify(run.result)], { type: 'application/json' });
      if (ctl.signal.aborted) return;
      if (blob.size > DOWNLOAD_BYTES) throw new Error('The result exceeds the download limit.');
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = `${title.replace(/[^\w.-]+/g, '_')}.${fmt?.ext ?? 'json'}`;
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 5000);
    } catch (e) {
      if (!ctl.signal.aborted) toasts.error(`Download as ${label} failed`, e);
    } finally {
      downloading = null;
    }
  }

  async function copyRaw() {
    try {
      await navigator.clipboard.writeText(
        JSON.stringify(outcome?.result ?? outcome?.explain, null, 2),
      );
      toasts.push('success', 'Copied JSON', undefined, 1500);
    } catch (e) {
      toasts.error('Could not copy', e);
    }
  }

  // --- split resize -------------------------------------------------------

  function startSplit(e: PointerEvent) {
    e.preventDefault();
    const y0 = e.clientY;
    const h0 = editorH;
    const move = (ev: PointerEvent) =>
      (editorH = Math.min(Math.max(h0 + ev.clientY - y0, 100), window.innerHeight - 200));
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  }

  // --- timing bar ---------------------------------------------------------
  const timing = $derived(outcome?.result?.meta?.timing);
  const phases = $derived(
    timing
      ? [
          { key: 'parse', ms: timing.parseMs, color: 'var(--text-3)' },
          { key: 'plan', ms: timing.planMs, color: 'var(--bnode)' },
          { key: 'exec', ms: timing.execMs, color: 'var(--spark)' },
          { key: 'serialize', ms: timing.serializeMs, color: 'var(--literal)' },
        ]
      : [],
  );
  const phaseTotal = $derived(
    Math.max(
      phases.reduce((a, p) => a + (p.ms || 0), 0),
      1e-9,
    ),
  );

  // Elapsed ticker while running
  let now = $state(performance.now());
  $effect(() => {
    if (outcome?.status !== 'running') return;
    const t = setInterval(() => (now = performance.now()), 100);
    return () => clearInterval(t);
  });

  // What the server reports about a read that runs for longer than a second.
  let serverProgress = $state<RunningQuery>();
  // The controller stands for one run, and its reader outlasts a switch to another tab.
  const followers = queryFollowers();
  const runningRead = $derived(
    outcome?.status === 'running' && !outcome.readEnded ? outcome : undefined,
  );
  const runningExecution = $derived(runningRead?.controller);
  const runningId = $derived(followedId(runningRead?.queryId, runningRead?.requestId));
  const runningTarget = $derived(runningRead?.pendingRead?.target);
  $effect(() => {
    if (!runningExecution || !runningId || !runningTarget) return;
    const follow = followers(runningExecution, runningTarget, runningId);
    const controller = new AbortController();
    const poller = poll(
      async () => {
        try {
          const q = await follow(controller.signal);
          if (!controller.signal.aborted) serverProgress = q;
          return true;
        } catch {
          // The progress is an extra: an older server or a refusal shows none.
          poller.stop();
          if (!controller.signal.aborted) serverProgress = undefined;
        }
      },
      { interval: 1000, immediate: false },
    );
    return () => {
      poller.stop();
      controller.abort();
      serverProgress = undefined;
    };
  });

  // the command palette (ROADMAP item 631): this page's commands and branches
  useCommands(() => [
    {
      id: 'query.run',
      label: () =>
        paletteSource === 'editor' && kind === 'UPDATE'
          ? target
            ? `Run update on ${target}`
            : 'Run update'
          : 'Run query',
      icon: 'play',
      shortcut: keymap['query.run'],
      keywords: ['execute', 'update'],
      writes: () => paletteSource === 'editor' && kind === 'UPDATE',
      active: () => canRun(paletteSource) && !!active.query.trim(),
      run: () => runCommand(paletteSource),
    },
    {
      id: 'query.format',
      label: 'Format query',
      icon: 'wand',
      shortcut: keymap['query.format'],
      keywords: ['pretty print', 'indent', 'tidy'],
      active: () => !!active.query.trim(),
      run: () => formatQuery(),
    },
    {
      id: 'query.explain',
      label: 'Explain query',
      icon: 'plan',
      keywords: ['plan', 'algebra'],
      active: () => !!ds && !!active.query.trim() && kind !== 'UPDATE',
      run: () => runExplain(),
    },
    { id: 'query.tab', label: 'New query tab', icon: 'plus', run: () => addTab() },
    {
      id: 'query.save',
      label: 'Save query…',
      icon: 'download',
      keywords: ['stored query'],
      active: () => canAdmin && !!active.query.trim(),
      run: openSave,
    },
    {
      id: 'query.history',
      label: 'Show or hide history',
      icon: 'clock',
      shortcut: keymap['query.history'],
      keywords: ['time slider', 'commits'],
      active: () => !!ds,
      run: toggleTime,
    },
    {
      id: 'query.paths',
      label: 'Find paths in result graph',
      shortcut: keymap['query.paths'],
      active: () => outcome?.view === 'graph',
      run: () => openPaths(),
    },
    {
      id: 'query.pattern',
      label: 'Show or hide the pattern pane',
      icon: 'graph',
      shortcut: keymap['query.pattern'],
      keywords: ['visual query'],
      run: () => (patternOpen ? void (patternOpen = false) : togglePattern('page')),
    },
  ]);
  useProvider(
    branchProvider({
      list: () => (branchList ?? []).map((b) => b.name),
      current: () => branch ?? MAIN,
      choose: (n) => (app.queryBranch = n === MAIN ? '' : n),
    }),
  );
  onMount(() => {
    webglOk = hasWebGL2();
    // A pinned Ask turn provides its own preview, results or save dialog.
    const handoff = app.takePendingQuery();
    const askHandoff = !!handoff?.question;
    if (handoff) {
      const {
        query,
        title,
        question,
        result,
        ask: text,
        saveExample: saveFlag,
        pattern: build,
      } = handoff;
      if (text) {
        askThread.show(text);
      } else if (saveFlag && question) {
        void openSaveExample({
          question: question.question ?? '',
          query,
          explanation: question.explanation,
        });
      } else if (question && result) {
        openTurn({ query, question, result, save: false });
      } else {
        addTab(query, title);
        if (question) active.ask = question;
        if (build) {
          patternOpen = true;
          if (isPhone) phoneTab = 'pattern';
          void tick().then(() => pattern?.focus());
        }
      }
    }
    if (navigation?.link) openLink(navigation.link);
    const onKey = (e: KeyboardEvent) => {
      const el = e.target as HTMLElement | null;
      if (e.defaultPrevented || launcher.open || hasOpenModal() || el?.closest?.('dialog')) return;
      if (e.key === 'Escape' && (savedOpen || optionsOpen || formatMenuOpen)) {
        e.preventDefault();
        savedOpen = optionsOpen = formatMenuOpen = false;
        return;
      }
      // Alt+P outside the editor (whose own keymap has it): the pane, or back to the editor
      if (matches(e, 'query.pattern') && !el?.closest?.('.cm-editor')) {
        e.preventDefault();
        void togglePattern(el?.closest?.('.ppane') ? 'pane' : 'page');
        return;
      }
      if (
        matches(e, 'query.history') &&
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey &&
        !el?.closest?.('input, textarea, select, [contenteditable], .cm-editor')
      ) {
        e.preventDefault();
        toggleTime();
        return;
      }
    };
    const onDoc = (e: MouseEvent) => {
      if (savedOpen && !(e.target as HTMLElement).closest('.saved')) savedOpen = false;
      if (formatMenuOpen && !(e.target as HTMLElement).closest('.format-group'))
        formatMenuOpen = false;
      if (optionsOpen && !(e.target as HTMLElement).closest('.options')) optionsOpen = false;
    };
    window.addEventListener('keydown', onKey);
    document.addEventListener('mousedown', onDoc);
    // a link with a commit reads it
    if (navigation && fromUrl && !navigation.link && !askHandoff && !urlParams.has('saved'))
      readHistoryLink();
    return () => {
      window.removeEventListener('keydown', onKey);
      document.removeEventListener('mousedown', onDoc);
    };
  });

  const isMac = isMacPlatform();
  let qtabsEl: HTMLDivElement | undefined = $state();
  // Keep the active query tab scrolled into view when switching or adding tabs.
  $effect(() => {
    void activeId;
    void tabs.length;
    void tick().then(() => {
      qtabsEl
        ?.querySelector<HTMLElement>('.qtab.active')
        ?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    });
  });
  const completion = {
    prefixes: () => app.prefixes(app.current),
    vocab: () => (app.current ? (app.vocab[app.current] ?? []) : []),
  };
</script>

<svelte:head
  ><title
    >{active.title} · {target ?? 'Query'}{app.queryAt ? ' · ' + app.queryAt : ''} | Sparkles</title
  ></svelte:head
>

<h1 class="sr-only">Query</h1>
{#snippet planProfile()}
  <PlanProfile
    trace={planTrace}
    executed={planSource?.executed ?? false}
    shown={planFocus}
    selected={planSel}
    peakBytes={planSource?.kind === 'result' ? outcome?.result?.meta.memory?.peakBytes : undefined}
  />
{/snippet}

<div class="page" style:--editor-h="{editorH}px">
  <!-- query tabs -->
  <div class="qtabs-bar">
    <div class="qtabs" role="tablist" aria-label="Query tabs" bind:this={qtabsEl}>
      {#each tabs as t (t.id)}
        <div class="qtab" class:active={t.id === activeId} role="presentation">
          {#if renaming === t.id}
            <input
              class="rename"
              aria-label="Query tab name"
              value={t.title}
              onblur={(e) => {
                t.title = e.currentTarget.value.trim() || t.title;
                renaming = null;
              }}
              onkeydown={(e) => {
                if (e.key === 'Enter') e.currentTarget.blur();
                if (e.key === 'Escape') renaming = null;
              }}
              {@attach (el) => el.select()}
            />
          {:else}
            <button
              class="qtab-btn"
              role="tab"
              aria-selected={t.id === activeId}
              onclick={() => selectTab(t.id)}
              ondblclick={() => (renaming = t.id)}
              title="Double-click to rename"
            >
              {#if outcomes[t.id]?.status === 'running'}<span
                  class="spinner"
                  role="img"
                  aria-label="Running"
                ></span>{/if}
              {#if outcomes[t.id]?.status === 'error'}<span
                  class="err-dot"
                  role="img"
                  aria-label="Query failed"
                ></span>{/if}
              {t.title}
            </button>
          {/if}
          <button class="qtab-x" aria-label="Close {t.title}" onclick={() => closeTab(t.id)}
            ><Icon name="x" size={12} /></button
          >
        </div>
      {/each}
    </div>
    <div class="qtabs-end">
      <button
        class="btn ghost icon sm add"
        aria-label="New query tab"
        title="New query tab"
        onclick={() => addTab()}
      >
        <Icon name="plus" size={14} />
      </button>
    </div>
  </div>

  <!-- the question of the tab, between the tab strip and the editor -->
  <div class="qhead-slot">
    {#if linkNotice}
      <div class="notice warn link-notice" role="alert">
        <Icon name="alert" size={14} />
        <span>{linkNotice}</span>
        <span class="spacer"></span>
        <button
          class="btn ghost icon sm"
          aria-label="Dismiss"
          title="Dismiss"
          onclick={() => (linkNotice = null)}><Icon name="x" size={12} /></button
        >
      </div>
    {/if}
    {#if hasQuestion(active.ask)}
      <QuestionHeader
        q={active.ask}
        check={checks[activeId]}
        edited={active.query !== active.ask.original}
        checking={!!checking[activeId]}
        {prefixes}
        {canAdmin}
        onrecheck={() => ds && target && void runCheck(activeId, active.query, target, ds)}
        onopen={openIri}
        onsave={() =>
          active.ask &&
          void openSaveExample(
            {
              question: active.ask.question ?? '',
              query: active.query,
              explanation: active.ask.explanation,
            },
            checks[activeId]?.text === active.query ? checks[activeId]?.result : undefined,
          )}
        onsuggest={() => void suggestExample()}
        onclose={() => (active.ask = undefined)}
      />
    {/if}
    {#if active.ask?.clarify && !(asking && asking.tabId === activeId)}
      {@const c = active.ask.clarify}
      <form
        class="clarify"
        aria-label="Clarify the question"
        onsubmit={(e) => {
          e.preventDefault();
          const v = new FormData(e.currentTarget).get('choice');
          if (typeof v === 'string') clarify(v);
        }}
      >
        <p class="clarify-q">{c.question}</p>
        <div class="choices" role="radiogroup" aria-label={c.question}>
          {#each c.choices as ch, i (ch.value + i)}
            <label><input type="radio" name="choice" value={ch.value} required /> {ch.label}</label>
          {/each}
        </div>
        <button class="btn sm primary" type="submit">Continue</button>
      </form>
    {/if}
    {#if active.ask?.failure && !(asking && asking.tabId === activeId)}
      <div class="notice warn ask-failure" role="alert">
        <Icon name="alert" size={14} />
        <span>{active.ask.failure}</span>
        <span class="spacer"></span>
        <button
          class="btn ghost icon sm"
          aria-label="Dismiss"
          title="Dismiss"
          onclick={() => active.ask && (active.ask.failure = undefined)}
          ><Icon name="x" size={12} /></button
        >
      </div>
    {/if}
  </div>

  <!-- toolbar -->
  <div class="toolstack">
    <div class="toolbar">
      <div class="toolbar-group">
        <span
          class="kind"
          data-kind={kind ?? ''}
          title="POST /{target ?? '…'}/{kind === 'UPDATE' ? 'update' : 'sparql'}"
          >{kind ?? 'SPARQL'}</span
        >
        <span class="target faint">
          POST
          <span class="mono">/{target ?? '…'}/{kind === 'UPDATE' ? 'update' : 'sparql'}</span>
        </span>
      </div>
      <span class="toolbar-sep"></span>
      <div class="toolbar-group">
        <div class="saved">
          <button
            class="btn sm"
            aria-haspopup="menu"
            aria-expanded={savedOpen}
            onclick={() => (savedOpen = !savedOpen)}
          >
            Library <Icon name="chevronDown" size={13} />
          </button>
          {#if savedOpen}
            <div class="dropdown-menu menu" role="menu">
              {#if closed.length}
                <div class="menu-head faint small" role="presentation">Recently closed</div>
                {#each closed as tab (tab.id)}
                  <button
                    role="menuitem"
                    class="dropdown-item"
                    title={tab.query}
                    onclick={() => {
                      closed = closed.filter((t) => t.id !== tab.id);
                      tabs.push(tab);
                      selectTab(tab.id);
                      savedOpen = false;
                    }}>Reopen {tab.title}</button
                  >
                {/each}
              {/if}
              <div class="menu-head faint small" role="presentation">Saved queries</div>
              {#each savedList as q (q.name)}
                <button role="menuitem" class="dropdown-item" onclick={() => openSaved(q)}>
                  <span
                    >{q.name}
                    <span class="faint mono small"
                      >{q.kind ?? ''}{Object.keys(q.parameters ?? {}).length
                        ? ` · ${Object.keys(q.parameters ?? {})
                            .map((n) => `?${n}`)
                            .join(' ')}`
                        : ''}</span
                    ></span
                  >
                  <span class="faint">{q.description ?? ''}</span>
                </button>
              {:else}
                <p class="faint small menu-note">
                  {savedError ?? `/${ds} has no saved queries.`}
                </p>
              {/each}
              <button
                role="menuitem"
                class="dropdown-item"
                onclick={openSave}
                disabled={!canAdmin || !active.query.trim() || queryKind(active.query) === 'UPDATE'}
                title={canAdmin ? undefined : `Requires admin access to /${ds}`}
              >
                <span><Icon name="plus" size={12} /> Save this query…</span>
                <span class="faint"
                  >A named query with typed parameters, for HTTP, MCP and the CLI</span
                >
              </button>
              {#if ds && active.query.trim() && queryKind(active.query) !== 'UPDATE'}
                <Promote
                  {ds}
                  branch={branch || 'main'}
                  target={{
                    kind: 'sparql',
                    query: addMissingPrefixes(active.query, app.prefixes(ds)),
                    refId: 'A',
                  }}
                />
              {/if}
              <div class="menu-head faint small" role="presentation">Examples</div>
              {#each EXAMPLES as ex, i (ex.title)}
                <button role="menuitem" class="dropdown-item" onclick={() => openExample(i)}>
                  <span>{ex.title}</span><span class="faint">{ex.description}</span>
                </button>
              {/each}
              {#if serverAsked?.length || askedList.length}
                <div class="menu-head faint small" role="presentation">Asked</div>
                <div class="menu-scroll" role="group" aria-label="Asked">
                  {#each serverAsked ?? [] as a (a.id)}
                    <div class="suggestion">
                      <button
                        role="menuitem"
                        class="dropdown-item s-text"
                        title={a.query}
                        onclick={() => openAsked(a)}
                      >
                        <span>{a.question}</span>
                        <span class="faint mono small one-line">{a.query.replace(/\s+/g, ' ')}</span
                        >
                      </button>
                      <button
                        class="btn ghost icon sm"
                        aria-label="Forget this question"
                        title="Remove it from your history on the server"
                        onclick={() => void forgetAsked(a.id)}
                        ><Icon name="trash" size={12} /></button
                      >
                    </div>
                  {/each}
                  {#each localAsked as a (a.question + a.at)}
                    <button
                      role="menuitem"
                      class="dropdown-item"
                      title={a.query}
                      onclick={() => openAsked(a)}
                    >
                      <span>{a.question}</span>
                      <span class="faint mono small one-line">{a.query.replace(/\s+/g, ' ')}</span>
                    </button>
                  {/each}
                </div>
              {/if}
              {#if canAdmin}
                <div class="menu-head faint small" role="presentation">Suggestions</div>
                <div class="menu-scroll" role="group" aria-label="Suggestions">
                  {#each suggestionList as s (s.id)}
                    <div class="suggestion">
                      <span class="s-text" title={s.query}
                        >{s.question}
                        <span class="faint small">by {s.by}</span></span
                      >
                      <span class="s-actions">
                        <button
                          class="btn sm"
                          onclick={() =>
                            void openSaveExample(
                              { question: s.question, query: s.query, explanation: s.explanation },
                              undefined,
                              s.id,
                            )}>Promote</button
                        >
                        <button class="btn ghost sm" onclick={() => void dismissSuggestion(s)}
                          >Dismiss</button
                        >
                      </span>
                    </div>
                  {:else}
                    <p class="faint small menu-note">
                      {suggestionsError ?? 'No suggested examples.'}
                    </p>
                  {/each}
                </div>
              {/if}
            </div>
          {/if}
        </div>
        <button
          class="btn sm"
          aria-pressed={timeOpen}
          aria-label="History"
          title="Move through the commits of the branch (H)"
          onclick={toggleTime}
        >
          <Icon name="clock" size={13} /><span class="lbl">History</span>
        </button>
        <div class="options">
          <button
            class="btn sm options-toggle"
            aria-expanded={optionsOpen}
            aria-controls="run-options"
            title="Branch, state, row limit and reasoning"
            onclick={() => (optionsOpen = !optionsOpen)}
          >
            <Icon name="sliders" size={13} /> Options{#if optionsSummary}<span
                class="opt-summary mono">{optionsSummary}</span
              >{/if}
            <Icon name="chevronDown" size={13} />
          </button>
          <div
            class="dropdown-menu run-options"
            hidden={!optionsOpen}
            id="run-options"
            role="group"
            aria-label="Run options"
          >
            {#if kind !== 'UPDATE'}
              <label
                class="at form-row"
                title={reasoningInfo
                  ? `The dataset has ${fmtInt(reasoningInfo.inferred)} triples inferred by ${reasoningInfo.profile} reasoning. ${REASONING_CHOICES.find((c) => c.value === reasoningMode)?.title ?? ''}`
                  : (REASONING_CHOICES.find((c) => c.value === reasoningMode)?.title ?? '')}
              >
                <span>Reasoning</span>
                <select class="select sm" bind:value={reasoningPref.mode} aria-label="Reasoning">
                  {#each REASONING_CHOICES as c (c.value)}
                    <option value={c.value} title={c.title}>{c.label}</option>
                  {/each}
                </select>
              </label>
              {#if queryTime}
                <label
                  class="at form-row"
                  title="The rules a demand or auto query derives with (reasoningProfile=)"
                >
                  <span>Profile</span>
                  <select
                    class="select sm"
                    bind:value={reasoningPref.profile}
                    aria-label="Reasoning profile"
                  >
                    {#each PROFILE_CHOICES as c (c.value)}
                      <option value={c.value}>{c.label}</option>
                    {/each}
                  </select>
                </label>
              {/if}
            {/if}
            {#if branchList}
              <label
                class="at form-row"
                title="The branch queries read and updates change (branch=)"
              >
                <span>Branch</span>
                <select class="select sm mono" bind:value={app.queryBranch} aria-label="Branch">
                  {#each branchList as b (b.name)}
                    <option value={b.name === MAIN ? '' : b.name}>{branchOption(b)}</option>
                  {/each}
                  {#if branch && !branchList.some((b) => b.name === branch)}
                    <option value={branch}>{branch}</option>
                  {/if}
                </select>
              </label>
            {/if}
            <label
              class="at form-row"
              title="Read a past state (at=): a commit number, commit:N, time:<RFC 3339> or snapshot:NAME. Empty reads the head; updates always apply to the head."
            >
              <span>At</span>
              <input
                class="input sm mono"
                class:invalid={!atOk}
                placeholder="head"
                list="at-options"
                size="12"
                aria-invalid={!atOk}
                bind:value={app.queryAt}
              />
              <datalist id="at-options">
                {#each snapshotNames as s (s)}<option value={s}></option>{/each}
              </datalist>
              {#if app.queryAt}
                <button
                  class="btn ghost icon sm"
                  aria-label="Read the head"
                  title="Read the head"
                  onclick={() => (app.queryAt = '')}><Icon name="x" size={11} /></button
                >
              {/if}
            </label>
            <label
              class="limit form-row"
              title="Maximum rows the server sends to the browser (send=)"
            >
              <span>Show</span>
              <select class="select sm" bind:value={limit}>
                {#each LIMITS as l (l)}<option value={l}>{fmtInt(l)} rows</option>{/each}
              </select>
            </label>
          </div>
        </div>
      </div>
      <div class="toolbar-end">
        {#if canAsk}
          <button
            class="btn sm"
            aria-pressed={askThread.open}
            title="Ask a question beside the editor ({formatShortcut(keymap['ask.open'])})"
            onmousedown={(e) => {
              if (!askThread.open) e.preventDefault();
            }}
            onclick={() => (askThread.open ? askThread.close() : askThread.show())}
          >
            <Icon name="sparkle" size={13} /><span class="lbl">Ask</span>
            {#if asking}<span class="spinner" aria-hidden="true"></span>{/if}
          </button>
        {/if}
        <button
          class="btn sm"
          aria-pressed={patternOpen}
          aria-label="Pattern"
          title="Show the query's pattern beside the editor ({formatShortcut(
            keymap['query.pattern'],
          )})"
          onclick={() => (patternOpen ? (patternOpen = false) : void togglePattern('page'))}
        >
          <Icon name="graph" size={13} /><span class="lbl">Pattern</span>
        </button>
        <div class="format-group">
          <button
            class="btn sm format"
            onclick={() => formatQuery()}
            disabled={!active.query.trim() || formatting}
            title="Format ({formatShortcut(keymap['query.format'])})"
          >
            <Icon name="wand" size={14} /><span class="lbl">Format</span>
          </button>
          <button
            class="btn sm format-more"
            aria-label="Format options"
            aria-haspopup="true"
            aria-expanded={formatMenuOpen}
            onclick={() => (formatMenuOpen = !formatMenuOpen)}
          >
            <Icon name="chevronDown" size={13} />
          </button>
          {#if formatMenuOpen}
            <div class="dropdown-menu end format-menu">
              <label class="dropdown-item check">
                <input type="checkbox" bind:checked={formatOnRun} />
                <span>Format on run</span>
              </label>
              <label class="dropdown-item check">
                <input type="checkbox" bind:checked={lintOn} />
                <span>Lint while typing</span>
              </label>
              <button class="dropdown-item" disabled={!fixable} onclick={() => void fixQuery()}>
                Fix lint problems
              </button>
            </div>
          {/if}
        </div>
        {#if lintOn && lintDiagnostics.length}
          <span
            class="lint-status"
            class:error={lintCount.error > 0}
            class:warning={lintCount.error === 0 && lintCount.warning > 0}
            role="status"
            title={lintDiagnostics
              .map((d) => `${d.line}:${d.column} ${d.message} [${d.rule}]`)
              .join('\n')}
          >
            <Icon name={lintCount.error || lintCount.warning ? 'alert' : 'info'} size={12} />
            {lintSummary(lintDiagnostics)}
          </span>
        {/if}
        <button
          class="btn sm"
          onclick={runExplain}
          disabled={!ds || kind === 'UPDATE'}
          title="Show algebra and plan without running"
        >
          <Icon name="plan" size={14} /> Explain
        </button>
        {#if ds && !branch && !app.queryAt && !timeOpen && !reasoningMode && !activeStored && (kind === 'SELECT' || kind === 'ASK')}
          <button
            class="btn sm"
            title="Watch this query on main at the dataset defaults"
            onclick={() => (liveOpen = true)}>Live</button
          >
        {/if}
        {#if explaining[activeId]}
          <button class="btn sm danger" onclick={() => explaining[activeId]?.abort()}
            >Cancel Explain</button
          >
        {/if}
        {#if outcome?.status === 'running' && outcome.controller}
          <button class="btn sm danger" onclick={cancel}><Icon name="x" size={14} /> Cancel</button>
        {:else}
          {#if kind === 'UPDATE'}
            <button
              class="btn sm"
              disabled={!canRun('editor') || !!app.queryAt}
              title="Show what the update would change before it is committed"
              onclick={(e) => {
                if (ds && target)
                  updatePreview = { context: runContext, ds, target, opener: e.currentTarget };
              }}><Icon name="eye" size={12} /> Preview</button
            >
          {/if}
          <button
            class="btn sm primary"
            onclick={() => runCommand('editor')}
            onkeydown={(e) => runKey(e, 'editor')}
            disabled={!canRun('editor')}
            title={kind === 'UPDATE' && ds && !mayWrite(ds)
              ? `Requires write access to /${ds}`
              : undefined}
          >
            <Icon name="play" size={12} />
            {kind === 'UPDATE' ? 'Run update' : 'Run'}
            <Kbd binding="query.run" variant="on-primary" size="xs" hideOnTouch class="kbd" />
          </button>
        {/if}
      </div>
      {#if activeStored}
        {@const form = forms[activeId] ?? {}}
        <div class="params" aria-label="Saved query parameters">
          <span class="small" title={activeStored.description ?? ''}
            ><Icon name="archive" size={12} /> <strong>{activeStored.name}</strong>
            <span class="faint">v{activeStored.version.version}</span></span
          >
          {#each Object.entries(activeStored.parameters ?? {}) as [pname, p] (pname)}
            <label class="param small" title={p.description ?? p.type}>
              <span class="mono">?{pname}{isRequired(p) ? '*' : ''}</span>
              {#if p.enum?.length}
                <select class="select sm" bind:value={form[pname]}>
                  {#if !isRequired(p)}<option value="">—</option>{/if}
                  {#each p.enum as v (String(v))}<option value={String(v)}>{String(v)}</option
                    >{/each}
                </select>
              {:else if inputType(p.type) === 'checkbox'}
                <input
                  type="checkbox"
                  checked={form[pname] === true}
                  onchange={(e) => (form[pname] = e.currentTarget.checked)}
                />
              {:else}
                <input
                  class="input sm"
                  type={inputType(p.type)}
                  step={p.type === 'integer' ? 1 : 'any'}
                  placeholder={placeholder(p.type)}
                  value={String(form[pname] ?? '')}
                  oninput={(e) => (form[pname] = e.currentTarget.value)}
                  onkeydown={(e) => runKey(e, 'saved')}
                />
              {/if}
            </label>
          {/each}
          {#if savedKind === 'UPDATE'}
            <span class="small"
              >Saved updates cannot run from this form. The editor runs its text without saved
              parameters.</span
            >
          {/if}
          <span class="spacer"></span>
          <button
            class="btn sm primary"
            onclick={() => runCommand('saved')}
            onkeydown={(e) => runKey(e, 'saved')}
            disabled={!canRun('saved')}
            title="Run the stored version with these values (/api/v1/datasets/{ds}/stored-queries/{activeStored.name}/run)"
          >
            <Icon name="play" size={12} /> Run saved query
          </button>
          {#if canAdmin}
            <button
              class="btn ghost icon sm"
              aria-label="Delete the saved query"
              title="Delete the saved query"
              onclick={deleteSaved}><Icon name="trash" size={13} /></button
            >
          {/if}
          <button
            class="btn ghost icon sm"
            aria-label="Detach the tab from the saved query"
            title="Detach the tab from the saved query"
            onclick={() => (active.stored = undefined)}><Icon name="x" size={12} /></button
          >
        </div>
      {/if}
    </div>
    {#if timeOpen && target}
      <TimeSlider
        bind:this={slider}
        ds={target}
        unavailable={unavailable[activeId]?.target === target
          ? unavailable[activeId].failure
          : undefined}
        onrefresh={() => delete unavailable[activeId]}
        bind:at={app.queryAt}
        bind:from={timeFrom}
        bind:against={timeAgainst}
        branches={(branchList ?? []).map((b) => b.name).filter((n) => n !== (branch || MAIN))}
        bind:compare
        memory={app.datasets.find((d) => d.name === ds)?.type === 'mem'}
        busy={preparingCurrent || outcome?.status === 'running'}
        lastReadMs={outcome?.elapsed ?? 0}
        paused={resultsFocused}
        announcement={announce}
        onshowdiff={(from, to) => {
          if (!ds) return;
          goto(diffGraphHref(resolve('/explore'), ds, to, from, { branch: branch || null }));
        }}
        onchange={onTimeChange}
        onclose={closeTime}
      />
      {#key target}
        <ValidTime {target} at={app.queryAt} url={page.url} />
      {/key}
    {/if}
  </div>

  <div
    class="editor-wrap"
    class:with-pattern={patternOpen}
    class:phone-pattern={isPhone && patternOpen && phoneTab === 'pattern'}
    style:--pattern-w="{patternW}px"
  >
    {#if isPhone && patternOpen}
      <div class="phone-tabs" role="tablist" aria-label="Query views">
        <button
          class="tab"
          role="tab"
          aria-selected={phoneTab === 'text'}
          onclick={() => (phoneTab = 'text')}>Text</button
        >
        <button
          class="tab"
          role="tab"
          aria-selected={phoneTab === 'pattern'}
          onclick={() => (phoneTab = 'pattern')}>Pattern</button
        >
      </div>
    {/if}
    <div class="editor-cell">
      <SparqlEditor
        bind:this={editor}
        docId={active.id}
        value={active.query}
        onchange={setQuery}
        onrun={(e) => runKey(e, 'editor')}
        onformat={() => void formatQuery()}
        onpattern={() => void togglePattern('editor')}
        marks={planTrace.marks(planFocus)}
        onplace={placeInPlan}
        {completion}
      />
    </div>
    {#if patternOpen && !isPhone}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions (A focusable ARIA separator is a keyboard-operated splitter.) -->
      <div
        class="vsplit"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize the Pattern pane"
        tabindex="0"
        aria-valuenow={patternW}
        onkeydown={(e) => {
          if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
          e.preventDefault();
          patternW = Math.max(
            240,
            Math.min(window.innerWidth - 240, patternW + (e.key === 'ArrowLeft' ? 20 : -20)),
          );
        }}
        onpointerdown={startPatternSplit}
      ></div>
    {/if}
    {#if patternShown}
      <div class="pattern-cell">
        <!-- a pane per tab, so each keeps its own drawing and layout -->
        {#key active.id}
          <PatternPane
            bind:this={pattern}
            text={active.query}
            tab={active.id}
            phone={isPhone}
            prefixes={app.prefixes(ds)}
            schema={patternSchema}
            count={patternCount}
            countKey={`${target ?? ''}|${patternAt ?? ''}`}
            onedit={(changes) => editor?.applyPattern(changes)}
            onundo={() => editor?.undo()}
            onredo={() => editor?.redo()}
            onescape={() => (isPhone ? (phoneTab = 'text') : editor?.focus())}
            onclose={() => (patternOpen = false)}
            plan={planOpen ? planSource?.plan : null}
            planNumbers={planOnPattern}
            planText={planSource?.text ?? null}
            planExecuted={planSource?.executed ?? true}
            planHeader={planSource?.header ?? null}
            planSelected={planHover ?? planSel}
            onplanselect={(id) => (planSel = id)}
            onplanhover={(id) => (planPoint = id)}
            onshowplan={showInPlan}
            planSwitch={planSource?.text != null && sameText(planSource.text, active.query)
              ? { on: planOnPattern, set: (on) => (planOnPattern = on) }
              : null}
          />
        {/key}
      </div>
    {/if}
  </div>

  <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions (A focusable ARIA separator is a keyboard-operated splitter.) -->
  <div
    class="splitter"
    role="separator"
    aria-orientation="horizontal"
    aria-label="Resize editor"
    tabindex="0"
    aria-valuenow={editorH}
    onkeydown={(e) => {
      if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return;
      e.preventDefault();
      editorH = Math.max(
        100,
        Math.min(window.innerHeight - 200, editorH + (e.key === 'ArrowUp' ? -20 : 20)),
      );
    }}
    onpointerdown={startSplit}
  ></div>

  <!-- results -->
  <section
    class="results"
    aria-label="Results"
    onfocusin={() => (resultsFocused = true)}
    onfocusout={() => (resultsFocused = false)}
  >
    <!-- a global answer's summary cites points, not rows, so it never renders here -->
    {#if showSummary && answer?.summary && !answer.global && outcome?.result}
      <AnswerSummary
        summary={answer.summary}
        rows={api.resultLength(outcome.result)}
        bind:collapsed={askPrefs.summaryCollapsed}
        {hoverRow}
        oncite={cite}
        ontrace={trace}
      >
        {#snippet badge()}<StaleBadge
            ds={outcome.ds}
            branch={outcome.branch}
            built={answerCommit}
            what="answer"
          />{/snippet}
      </AnswerSummary>
      <CitationDrillDown request={traced} {prefixes} onclose={() => (traced = null)} />
    {/if}
    {#if answer?.global && !outcome && ds}
      <GlobalAnswer
        {ds}
        {prefixes}
        answer={answer.global}
        summary={answer.summary}
        busy={!!asking}
        onlocal={() => answerFrom('local')}
      />
    {:else if !outcome}
      <div class="empty">
        <Icon name="query" size={22} />
        {#if auth.error}
          <p role="alert">Could not check access. {auth.error}</p>
          <button class="btn" disabled={auth.rechecking} onclick={() => auth.load()}
            >Retry access check</button
          >
        {:else if app.datasetsError}
          <p role="alert">{app.datasetsError}</p>
          <button class="btn" onclick={() => app.refreshDatasets()}>Retry loading datasets</button>
        {:else if app.datasetsLoaded && !ds && auth.who}
          {#if auth.hasServer('server-admin')}
            <a class="btn" href={resolve('/datasets') + '?new=1'}>Create your first dataset</a>
            <a class="btn" href={resolve('/datasets') + '?demo=1'}>Load a demo dataset</a>
          {:else}
            <p>No datasets are available. Ask a dataset administrator for read access.</p>
          {/if}
        {:else}
          <p>Run a query to see results here.</p>
          {#if ds && auth.who}
            <div class="row">
              <button class="btn sm" onclick={() => (savedOpen = true)}>Choose a query</button>
              <a class="btn sm" href={resolve('/browse') + '?ds=' + encodeURIComponent(ds)}
                >Browse data</a
              >
              {#if auth.can(ds, 'admin')}<a
                  class="btn sm"
                  href={resolve('/datasets/[name]', { name: ds })}>Manage dataset</a
                >{/if}
            </div>
          {/if}
        {/if}
        <p class="faint">
          <Kbd binding="query.run" size="xs" /> in the editor runs its text. Type a prefix like
          <span class="mono">foaf:</span> for completions; missing PREFIX lines are added for you.
        </p>
      </div>
    {:else}
      {#if outcome.result || outcome.explain || outcome.status === 'running'}
        <div class="rbar">
          <div class="tabs" role="tablist">
            {#if outcome.result || (outcome.status === 'running' && outcome.view !== 'explain')}
              <button
                class="tab"
                role="tab"
                aria-selected={viewShown === 'table'}
                onclick={() => setView('table')}
              >
                <Icon name="table" size={14} /> Table
                {#if outcome.result}
                  {@const c = coverage(outcome.result)}
                  <span class="count" title={coverageLabel(c)}>
                    {#if c.truth !== undefined}
                      {coverageLabel(c)}
                    {:else if c.prefixTotal === null}
                      {fmtInt(c.rows)}+
                    {:else if c.prefixTotal !== undefined}
                      {fmtInt(c.rows)} of {fmtInt(c.prefixTotal)}
                    {:else}
                      {fmtInt(c.rows)}
                    {/if}
                  </span>
                {/if}
              </button>
              {#if outcome.result?.queryType !== 'ASK'}
                <button
                  class="tab"
                  role="tab"
                  aria-selected={viewShown === 'graph'}
                  onclick={() => setView('graph')}
                >
                  <Icon name="graph" size={14} /> Graph
                </button>
              {/if}
              {#if hasMap}
                <button
                  class="tab"
                  role="tab"
                  aria-selected={viewShown === 'map'}
                  onclick={() => setView('map')}
                >
                  <Icon name="map" size={14} /> Map
                </button>
              {/if}
              {#if outcome.result?.queryType === 'SELECT' && outcome.query && resultVars.length}
                <button
                  class="tab"
                  role="tab"
                  aria-selected={viewShown === 'facets'}
                  title="Histograms of the properties of a variable's values"
                  onclick={() => setView('facets')}
                >
                  <Icon name="filter" size={14} /> Facets
                </button>
              {/if}
              <button
                class="tab"
                role="tab"
                aria-selected={viewShown === 'plan'}
                onclick={() => setView('plan')}
              >
                <Icon name="plan" size={14} /> Plan
              </button>
              {#if outcome.query}
                <button
                  class="tab"
                  role="tab"
                  aria-selected={viewShown === 'pattern'}
                  onclick={() => setView('pattern')}
                >
                  <Icon name="graph" size={14} /> Pattern
                </button>
              {/if}
              <button
                class="tab"
                role="tab"
                aria-selected={viewShown === 'raw'}
                onclick={() => setView('raw')}
              >
                <Icon name="code" size={14} /> Raw
              </button>
            {/if}
            {#if outcome.explain || outcome.view === 'explain'}
              <button
                class="tab"
                role="tab"
                aria-selected={viewShown === 'explain'}
                onclick={() => setView('explain')}
              >
                <Icon name="zap" size={14} /> Explain
              </button>
            {/if}
          </div>
          {#if outcome.reasoning === false && outcome.view !== 'explain'}
            <span
              class="badge"
              title="Ran with reasoning=false: materialized inferences were excluded"
              >no inferences</span
            >
          {/if}
          {#if outcome.result?.derivation && outcome.view !== 'explain'}
            {@const d = outcome.result.derivation}
            <span
              class="badge derivation mono"
              title="Sparkles-Reasoning: {d.mode} reasoning derived {fmtInt(
                d.derived,
              )} facts in {fmtInt(d.tables)} tables, {fmtInt(d.cached)} of them from the cache"
              >{d.mode} · {fmtCompact(d.derived)} derived · {d.cached}/{d.tables} cached</span
            >
          {/if}
          {#if activeComparison}
            {@const c = activeComparison}
            <span
              class="badge comparison mono"
              class:pos={(c.rowDelta ?? 0) > 0}
              data-testid="reasoning-comparison"
              title="{c.current.label} {coverageLabel(c.current)} vs Off {coverageLabel(
                c.baseline,
              )}"
            >
              {c.current.label}
              {coverageLabel(c.current)} · {fmtMs(c.current.elapsedMs)}
              vs Off {coverageLabel(c.baseline)} · {fmtMs(c.baseline.elapsedMs)}
              {#if c.rowDelta != null}
                · {c.rowDelta >= 0 ? '+' : ''}{fmtInt(c.rowDelta)} rows{/if}
            </span>
          {:else if comparingReasoning}
            <button class="btn xs" onclick={() => comparingReasoning.controller.abort()}>
              Cancel comparison {#if comparingReasoning.progress}· {fmtInt(
                  comparingReasoning.progress.rows,
                )} rows · {fmtBytes(comparingReasoning.progress.bytes)}{/if}
            </button>
          {:else if outcome.result && comparisonScope(activeId, outcome) && outcome.reasoning !== false && outcome.view !== 'explain'}
            <button
              type="button"
              class="btn xs ghost"
              disabled={outcome.status !== 'done'}
              onclick={() => void compareAgainstOff()}
              data-testid="compare-off-btn">Compare vs Off</button
            >
          {/if}
          <span class="spacer"></span>
          {#if outcome.result?.meta.readReceipt !== undefined && outcome.view !== 'explain'}
            {@const { at, meta } = outcome.result}
            {@const scope = onBranch(outcome.ds, outcome.branch)}
            <ReadReceiptBadge
              value={meta.readReceipt}
              scope={receiptScope(
                scope,
                at?.historical ? (at.commit ?? null) : null,
                outcome.branch ? { branchId: meta.datasetId } : { datasetId: meta.datasetId },
              )}
              head={outcome.branch ? null : (receiptHead ?? null)}
              answer={{ commit: meta.commit, conflict: outcome.answerConflict }}
            />
          {/if}
          {#if outcome.result?.at?.historical && outcome.view !== 'explain'}
            {@const at = outcome.result.at}
            <span
              class="badge commit past"
              title="A past state of {onBranch(
                outcome.ds,
                outcome.branch,
              )}, read with at={at.selector}{at.datetime ? ` (${at.datetime})` : ''}"
              >{onBranchLabel(outcome.branch, atLabel(at))}</span
            >
          {:else if outcome.result?.meta.commit != null && outcome.view !== 'explain'}
            {@const c = outcome.result.meta.commit}
            <span
              class="badge commit"
              title="The result was read at commit {c} of {onBranch(
                outcome.ds,
                outcome.branch,
              )}{outcome.result.meta.datasetId
                ? ` (dataset id ${outcome.result.meta.datasetId})`
                : ''}"
              >{outcome.branch
                ? onBranchLabel(outcome.branch, `at commit ${c}`)
                : `commit ${c}`}</span
            >
          {/if}
          {#if outcome.status === 'running'}
            <span class="row faint"
              ><span class="spinner"></span> Running {fmtMs(
                now - (outcome.runningSince ?? outcome.startedAt),
              )}{#if outcome.queryId}{' '}· {outcome.queryId}{/if}{#if outcome.progress}{' '}· {fmtInt(
                  outcome.progress.rows,
                )} rows · {fmtBytes(outcome.progress.bytes)}{/if}</span
            >
            {#if serverProgress}<span class="faint"
                ><RunningQueryProgress query={serverProgress} /></span
              >{/if}
          {:else if timing && outcome.view !== 'explain'}
            <div class="timing" title="Server-side timing">
              <div class="tbar">
                {#each phases as ph (ph.key)}
                  <span
                    style:width="{(ph.ms / phaseTotal) * 100}%"
                    style:background={ph.color}
                    title="{ph.key} {fmtMs(ph.ms)}"
                  ></span>
                {/each}
              </div>
              <div class="tlegend">
                {#each phases as ph (ph.key)}
                  <span><i style:background={ph.color}></i>{ph.key} {fmtMs(ph.ms)}</span>
                {/each}
                <strong>{fmtMs(timing.totalMs)}</strong>
              </div>
            </div>
          {/if}
        </div>
      {/if}

      {#if outcome.explainError}<div class="notice warn" role="alert">
          Explain failed. {outcome.explainError.message}
          {#if outcome.explainError.query !== active.query}
            <details>
              <summary>Submitted Explain query</summary>
              <pre>{outcome.explainError.query}</pre>
            </details>
          {/if}
        </div>{/if}
      {#if qlSummary.hasReasoningOps}
        <QlRewriteInspector
          summary={qlSummary}
          explaining={outcome?.status === 'running' && outcome?.view === 'explain'}
          onexplain={runExplain}
          initialOpen={outcome?.view === 'explain' && qlSummary.isQlRewrite}
        />
      {/if}

      {#if outcome.result && ['table', 'graph', 'map', 'facets'].includes(outcome.view)}
        {#if selectionEdit?.tab === activeId && selectionEdit.text === active.query}
          <button
            class="btn sm"
            onclick={() => {
              editor?.undo();
              selectionEdit = undefined;
            }}>Undo selection edit</button
          >
        {/if}
        <SelectionBar
          onuse={resultVars.length ? useSelection : undefined}
          vars={resultVars}
          bind:usevar={useVar}
          onvarpick={() => (useVarPicked = true)}
        />
      {/if}
      {#if outcome.result && outcome.view !== 'explain'}
        {@const m = outcome.result.meta}
        {#if outcome.identityConflict}
          <div class="notice warn" role="alert">
            Comparison unavailable. The server returned conflicting dataset, branch, commit or graph
            scope information. Only the received result is shown.
          </div>
        {/if}
        {#if m.truncated || m.describeTruncated}
          <div class="notice warn" role="status">
            Partial result. {coverageLabel(coverage(outcome.result))}.
            {#if m.describeTruncated}
              The server reached its DESCRIBE limit. Narrow the query to get a complete result.
            {:else}
              {m.truncated === 'bytes'
                ? 'The browser reached its ' + fmtBytes(RESULT_BYTES) + ' preview limit.'
                : 'The row limit was reached.'}
              Narrow the query or download the original run.
            {/if}
            {#if m.truncated && m.missingPreviewReceipt}
              The requested read receipt is unavailable because the browser truncated this preview.
            {/if}
          </div>
        {:else if api.totalUnknown(m)}
          <div class="notice">
            <Icon name="info" size={14} />
            Showing the first {fmtInt(m.sentRows)} results. The server streamed the answer and stopped
            at the row limit, so there may be more and the total is unknown. Raise the row limit to see
            more.
          </div>
        {:else if m.totalRows != null && m.sentRows < m.totalRows}
          <div class="notice">
            <Icon name="info" size={14} />
            Showing the first {fmtInt(m.sentRows)} of {fmtInt(m.totalRows)} results. Raise the row limit
            to see more.
          </div>
        {/if}
      {/if}

      {#if outcome.result?.inferences && outcome.view !== 'explain'}
        {@const inf = outcome.result.inferences}
        <div class="notice warn">
          <Icon name="alert" size={14} />
          {inf.commitsSince != null
            ? `Includes inferences that are ${fmtInt(inf.commitsSince)} commit${inf.commitsSince === 1 ? '' : 's'} out of date.`
            : inf.stale
              ? 'Includes inferences that are out of date.'
              : 'Includes inferences whose freshness is unknown.'}
          <a href={resolve('/datasets/[name]', { name: outcome.ds })}>Re-run reasoning</a>
        </div>
      {/if}

      {#if comparing && diffView && outcome.view !== 'explain'}
        <div class="diffbar" role="group" aria-label="Changes between the two commits">
          {#if isTooLarge(diffView)}
            <Icon name="info" size={14} />
            {#if diffView.cut}
              <span
                >The results were truncated ({rowCount(diffView.left)}
                {resultNoun}s before, {rowCount(diffView.right)} after), so only the counts are compared
                and the later state is shown.</span
              >
            {:else}
              <span
                >More than {fmtInt(ROW_DIFF_LIMIT)}
                {resultNoun}s on one side ({fmtInt(diffView.left)} before,
                {fmtInt(diffView.right)} after), too many to compare in the browser, so the later state
                is shown.</span
              >
            {/if}
            {#if needsServer}
              {#if outcome.diffReasoning !== undefined}
                {@render serverCompare()}
              {:else}
                <span
                  >Server comparison cannot reproduce the reasoning settings for these results.
                  Narrow the query or rerun with reasoning Off or Materialized.</span
                >
              {/if}
            {/if}
          {:else}
            {#if outcome.view !== 'table'}
              <span
                >{fmtInt(diffView.added)} added, {fmtInt(diffView.removed)} removed, {fmtInt(
                  diffView.unchanged,
                )} unchanged</span
              >
            {/if}
            {#each outcome.view === 'table' ? CHANGE_FILTERS : [] as f (f)}
              <button
                class="chip"
                class:on={changeFilter === f}
                aria-pressed={changeFilter === f}
                onclick={() => (changeFilter = f)}
              >
                {f}
                <span class="faint">{fmtInt(filterCount(f))}</span>
              </button>
            {/each}
            <span class="faint small">
              {resultNoun}s added (<span class="plus">+</span>) or removed (<span class="minus"
                >−</span
              >) {outcome.baseFrom?.against
                ? `against the head of ${outcome.baseFrom.against}`
                : 'since the earlier commit'}
            </span>
          {/if}
        </div>
      {/if}
      {#if serverNow?.status === 'done' && serverNow.data}
        <div class="diffbar" role="status">
          <Icon name="check" size={14} />
          <span>{serverSummary(serverNow.data)}</span>
          <span class="faint small"
            >Compared on the server, commit {serverNow.data.from.commit.seq} to commit {serverNow
              .data.to.commit.seq}. The table lists the differing rows.</span
          >
        </div>
      {/if}

      <div class="rbody">
        {#if outcome.status === 'error' && outcome.error}
          {@const err = outcome.error}
          {@const rejection = rejectionReport(err)}
          <div class="pad">
            <div class="error-box">
              {#if err instanceof api.ApiError && err.budget}
                <strong>{api.budgetHint(err.budget)}</strong>
                <div class="muted">{err.message}</div>
              {:else}
                <strong>{err.message}</strong>
              {/if}
              {#if err instanceof api.ApiError && err.line}
                <span class="muted"
                  >at line {err.line}{#if err.column}, column {err.column}{/if}</span
                >
                {#if outcome.savedErrorSource}
                  {@const source = outcome.savedErrorSource}
                  <details open>
                    <summary>Saved query {source.name} (version {source.version})</summary>
                    {#if source.query}<pre>{source.query}</pre>{/if}
                  </details>
                {:else if outcome.query === active.query}
                  <button
                    class="btn sm ghost"
                    onclick={() =>
                      editor?.showError((err as api.ApiError).line, (err as api.ApiError).column)}
                    >Show in editor</button
                  >
                {:else if outcome.query}
                  <details open>
                    <summary>The draft changed. This error belongs to the submitted query.</summary>
                    <pre>{outcome.query}</pre>
                  </details>
                {:else}
                  <span>The error belongs to the saved query on the server.</span>
                {/if}
              {/if}
              {#if rejection}<GuardReportView
                  report={rejection}
                  prefixes={app.prefixes(onBranch(outcome.ds, outcome.branch))}
                />{/if}
              {#if err instanceof api.ApiError && err.detail}<pre>{err.detail}</pre>{/if}
              {#if err instanceof api.ApiError && err.requestId}
                <div class="faint rid">Request <span class="mono">{err.requestId}</span></div>
              {/if}
              {#if err instanceof api.ApiError && err.body?.plan && outcome.query}
                <div>
                  <button
                    class="btn sm"
                    aria-expanded={!!outcome.whyOpen}
                    onclick={() => (outcome.whyOpen = !outcome.whyOpen)}
                  >
                    <Icon name="info" size={13} /> Explain why
                  </button>
                </div>
              {/if}
            </div>
          </div>
          {#if outcome.whyOpen && err instanceof api.ApiError && err.body?.plan}
            {@const { plan: failedPlan, commit: failedCommit, ...failedBody } = err.body}
            <div class="why-plan">
              <ExplainedPlan
                ds={onBranch(outcome.ds, outcome.branch)}
                query={outcome.query}
                plan={failedPlan as api.PlanNode}
                commit={typeof failedCommit === 'number' ? failedCommit : undefined}
                error={failedBody}
                {prefixes}
                open
                select={planSel}
                light={planPoint}
                onselectop={selectOperator}
                onhoverop={(id) => (planHover = id)}
                onclearop={() => (planSel = null)}
                profile={planProfile}
              />
            </div>
          {/if}
        {:else if liveRun?.progress && outcome.status === 'running'}
          <LivePlan
            progress={liveRun.progress}
            plan={liveRun.plan}
            elapsedMs={now - (outcome.runningSince ?? outcome.startedAt)}
            stopping={!!liveRun.stopping}
            onstop={() => void stopLive('stop')}
            onexplain={liveRun.text == null ? undefined : () => void stopLive('explain')}
            {prefixes}
            selected={planSel}
            lit={planPoint ? new Set([planPoint]) : null}
            onselect={selectOperator}
            onhover={(id) => (planHover = id)}
            onclear={() => (planSel = null)}
            footer={planProfile}
          />
        {:else if liveRun?.progress}
          <div class="stopped">
            <div class="notice" role="status">
              Stopped after {fmtMs(liveRun.progress.elapsedMs)}. The counts are partial.
            </div>
            <div class="why-plan">
              <ExplainedPlan
                ds={onBranch(outcome.ds, outcome.branch)}
                query={outcome.query}
                plan={liveRun.plan ?? liveRun.progress.plan}
                error={stoppedError(liveRun.progress)}
                {prefixes}
                open={liveRun.stopping === 'explain'}
                select={planSel}
                light={planPoint}
                onselectop={selectOperator}
                onhoverop={(id) => (planHover = id)}
                onclearop={() => (planSel = null)}
                profile={planProfile}
              />
            </div>
          </div>
        {:else if outcome.updated}
          <div class="empty">
            <Icon name="check" size={22} />
            <p>
              Update applied to <strong>{outcome.ds}</strong>{#if outcome.branch}{' '}on the branch
                <strong class="mono">{outcome.branch}</strong>{/if} in {fmtMs(outcome.updated.ms)}.
            </p>
            {#if outcome.updated.result?.receipt}
              {@const r = outcome.updated.result.receipt}
              {#if r.committed}
                {@const parent = commitParent(r.commit)}
                <p class="receipt">
                  <span class="badge iri" title="{r.commit.ref} · {r.commit.timestamp}"
                    >{receiptSummary(r)}</span
                  >
                  <span class="faint">{fmtInt(r.commit.quads)} quads after</span>
                  {#if parent != null && r.dataset === outcome.ds && (r.commit.branch == null || r.commit.branch === (outcome.branch ?? MAIN))}
                    <a
                      class="btn ghost sm"
                      title="Draw what this write changed as a graph"
                      href={diffGraphHref(
                        resolve('/explore'),
                        outcome.ds,
                        `commit:${r.commit.seq}`,
                        `commit:${parent}`,
                        { branch: outcome.branch },
                      )}
                      onclick={() => app.setDataset(outcome.ds)}
                      ><Icon name="graph" size={12} /> Show on graph</a
                    >
                  {/if}
                </p>
              {:else}
                <p class="faint">{receiptSummary(r)}.</p>
              {/if}
            {/if}
            {#if outcome.updated.result}
              {@const u = outcome.updated.result}
              <p class="faint">
                {fmtInt(u.inserted)} quad{u.inserted === 1 ? '' : 's'} inserted, {fmtInt(u.deleted)} deleted
                ({u.operations} operation{u.operations === 1 ? '' : 's'}).
              </p>
            {/if}
          </div>
        {:else if outcome.view === 'explain'}
          {#if outcome.explain}
            <div class="explain">
              <div class="algebra">
                <div class="sub-head">Algebra <span class="faint">(SSE)</span></div>
                <pre class="mono">{formatSse(outcome.explain.algebra)}</pre>
              </div>
              <div class="explain-plan">
                <ExplainedPlan
                  ds={onBranch(outcome.explain.ds, outcome.explain.branch)}
                  query={outcome.explainQuery}
                  plan={outcome.explain.plan}
                  executed={false}
                  {prefixes}
                  onPattern={planOnPattern}
                  onpattern={(on) => (planOnPattern = on)}
                  select={planSel}
                  light={planPoint}
                  onselectop={selectOperator}
                  onhoverop={(id) => (planHover = id)}
                  onclearop={() => (planSel = null)}
                  profile={planProfile}
                />
              </div>
            </div>
          {:else}
            <div class="empty"><span class="spinner"></span></div>
          {/if}
        {:else if outcome.result}
          {@const r = outcome.result}
          {@const tableScope = {
            target: onBranch(outcome.ds, outcome.branch),
            at: resultState(r) ?? (readAt(r.at) || outcome.at),
            baseTarget: outcome.baseFrom?.ds,
            baseAt: outcome.baseFrom?.at,
          }}
          {#if !comparing && !emptyPreview(r) && (isEmptyResult(r) || (statements && !statements.length))}
            <div class="notice" role="status">
              <span>{r.queryType === 'ASK' ? 'ASK returned false.' : 'No matches.'}</span>
              {#if outcome.storedName}
                <button
                  class="btn sm"
                  onclick={() => void openSaved({ name: outcome.storedName! } as api.StoredQuery)}
                  >Review saved parameters</button
                >
              {:else if outcome.query && outcome.query !== active.query}
                <button class="btn sm" onclick={() => addTab(outcome.query, 'Submitted query')}
                  >Open submitted query</button
                >
              {:else}
                <button class="btn sm" onclick={() => editor?.focus()}>Edit query</button>
              {/if}
              <button class="btn sm" onclick={() => (savedOpen = true)}>Try an example</button>
            </div>
          {/if}
          {#if outcome.view === 'table'}
            {#if emptyPreview(r)}
              <div class="empty">No complete row fit in the preview.</div>
            {:else if r.queryType === 'ASK'}
              <div class="ask">
                <span class="ask-val" class:yes={r.boolean}>{r.boolean ? 'true' : 'false'}</span>
                <span class="faint">ASK result</span>
                {@render emptyWhy(outcome.diagnosis)}
              </div>
            {:else if serverTable}
              {#if serverTable.rows.length}
                <ResultTable
                  {...tableScope}
                  vars={serverTable.vars}
                  rows={serverTable.rows}
                  marks={serverTable.marks}
                  {prefixes}
                  onopen={openIri}
                />
              {:else}
                <div class="empty">The two commits return the same rows.</div>
              {/if}
            {:else if statements}
              {#if (shownDiff ? shownDiff.rows : statements).length}
                <ResultTable
                  {...tableScope}
                  vars={['subject', 'predicate', 'object', 'graph']}
                  graphColumn
                  rows={shownDiff ? shownDiff.rows : statements}
                  marks={shownDiff?.marks}
                  {prefixes}
                  onopen={openIri}
                />
              {:else if shownDiff}
                <div class="empty">No {changeFilter} statements between these commits.</div>
              {:else}
                <div class="empty">The query matched no triples.</div>
              {/if}
            {:else if (shownDiff ? shownDiff.rows.length : r.rows?.length) ?? 0}
              <ResultTable
                {...tableScope}
                vars={r.vars ?? []}
                why={!shownDiff ? rowExplanations(r.meta.plan, r.vars ?? []) : undefined}
                onwhy={(triple, opener) =>
                  (whyTarget = {
                    kind: 'triple',
                    triple,
                    context: rowWhyContext(
                      outcome?.reasoning,
                      outcome?.reasoningProfile ?? outcome?.evidence?.profile,
                    ),
                    opener,
                    past: !!r.at?.historical,
                    badge: activeRuleBadge ?? 'Query result',
                  })}
                rows={shownDiff ? shownDiff.rows : (r.rows ?? [])}
                marks={shownDiff?.marks}
                {prefixes}
                onopen={openIri}
                cited={showSummary && !shownDiff ? citedRows : undefined}
                {highlight}
                onhover={showSummary && !shownDiff ? (row) => (hoverRow = row) : undefined}
              />
            {:else if shownDiff}
              <div class="empty">
                No {changeFilter === 'all' ? '' : `${changeFilter} `}rows between these commits.
              </div>
            {:else}
              <div class="empty">
                <p>No results.</p>
                {#if outcome.diagnosis?.state === 'done' && outcome.diagnosis.d.empty}
                  {@render emptyWhy(outcome.diagnosis)}
                {:else}
                  <p class="faint">
                    The pattern matched nothing in <strong>{outcome.ds}</strong>. Check IRIs and
                    prefixes, or try the Explain view.
                  </p>
                  {@render emptyWhy(outcome.diagnosis)}
                {/if}
              </div>
            {/if}
          {:else if outcome.view === 'graph'}
            <!-- svelte-ignore a11y_no_static_element_interactions -->
            <div class="graph-view" onkeydown={onGraphKey}>
              <div class="gopts">
                {#if r.queryType === 'SELECT'}
                  {#each ['s', 'p', 'o'] as const as role (role)}
                    <label class="row">
                      <span class="faint"
                        >{role === 's' ? 'Subject' : role === 'p' ? 'Predicate' : 'Object'}</span
                      >
                      <select class="select sm" bind:value={gCols[role]}>
                        <option value="">{role === 'p' ? '(column name)' : '—'}</option>
                        {#each r.vars ?? [] as v (v)}<option value={v}>?{v}</option>{/each}
                      </select>
                    </label>
                  {/each}
                {:else if graphNames.some((name) => name !== graphName(null))}
                  <label class="row">
                    <span class="faint">Graph</span>
                    <select
                      class="select sm"
                      value={graphNames.includes(outcome.graphFilter ?? '')
                        ? outcome.graphFilter
                        : ''}
                      onchange={(e) => {
                        if (outcome) outcome.graphFilter = e.currentTarget.value;
                      }}
                    >
                      <option value="">All graphs</option>
                      {#each graphNames as name (name)}<option value={name}>{name}</option>{/each}
                    </select>
                  </label>
                {/if}
                <label class="row check" class:disabled={!hasTypeEdges}>
                  <input type="checkbox" bind:checked={hideTypes} disabled={!hasTypeEdges} /> Hide rdf:type
                </label>
                <label class="row check"
                  ><input type="checkbox" bind:checked={hideLiterals} /> Hide literals</label
                >
                {#if sameAsGraph.sameAsEdgeCount > 0}
                  <label
                    class="row check"
                    title="Fold owl:sameAs equivalent nodes into collapsible cluster nodes"
                  >
                    <input type="checkbox" bind:checked={collapseSameAs} />
                    Collapse sameAs ({sameAsGraph.clusters.length})
                  </label>
                {/if}
                <label class="row">
                  <span class="faint">Max nodes</span>
                  <select class="select sm" bind:value={maxNodes}>
                    {#each [100, 250, 400, 1000, 2500] as n (n)}<option value={n}>{n}</option
                      >{/each}
                    {#if webglOk && !webglReason}
                      {#each [10000, 50000, 100000] as n (n)}<option value={n}
                          >{fmtInt(n)} (WebGL)</option
                        >{/each}
                    {/if}
                  </select>
                </label>
                <label class="row">
                  <span class="faint">Renderer</span>
                  <select
                    class="select sm"
                    value={rendererOverride ?? 'auto'}
                    onchange={(e) => {
                      const v = (e.currentTarget as HTMLSelectElement).value;
                      rendererOverride = v === 'auto' ? null : (v as Renderer);
                    }}
                    aria-label="Renderer"
                  >
                    <option value="auto">Automatic</option>
                    <option value="cytoscape">Canvas</option>
                    <option value="webgl" disabled={!webglOk || !!webglReason}>WebGL</option>
                  </select>
                </label>
                <span class="spacer"></span>
                {#if drawnGraph.nodes.length}
                  <button
                    class="btn sm"
                    aria-pressed={pathsOpen}
                    title="Find paths between two entities ({formatShortcut(
                      keymap['query.paths'],
                    )})"
                    onclick={() => (pathsOpen ? closePaths() : openPaths())}
                    ><Icon name="route" size={13} /> Paths</button
                  >
                  <LensMenu
                    {lenses}
                    short={(iri) => shortLabel(iri, prefixes)}
                    keys={outcome.view === 'graph'}
                  />
                  <button
                    class="btn sm"
                    aria-pressed={graphList}
                    title="The drawn nodes as a list, with a column per lens"
                    onclick={() => (graphList = !graphList)}
                    ><Icon name="table" size={13} /> List</button
                  >
                {/if}
                <span class="faint"
                  >{fmtInt(
                    choice.renderer === 'webgl' ? graph.nodes.length : canvasGraph.nodes.length,
                  )} nodes,
                  {fmtInt(
                    choice.renderer === 'webgl' ? graph.edges.length : canvasGraph.edges.length,
                  )} edges</span
                >
              </div>
              {#if graph.totalNodes > 100000}
                <div class="notice warn">
                  <Icon name="alert" size={14} />
                  This result has {fmtInt(graph.totalNodes)} nodes. Open the overview or narrow the query
                  ({fmtInt(api.resultLength(r))} rows).
                  <a class="btn sm" href={resolve('/explore')}>Overview</a>
                </div>
              {:else if canvasGraph.truncated || (choice.renderer === 'webgl' && graph.truncated)}
                <div class="notice warn">
                  <Icon name="alert" size={14} />
                  Showing {fmtInt(
                    choice.renderer === 'webgl' ? graph.nodes.length : canvasGraph.nodes.length,
                  )}
                  of {fmtInt(graph.totalNodes)} nodes. Add a LIMIT to narrow the result, or raise Max
                  nodes.
                </div>
              {/if}
              {#if choice.reason && graph.nodes.length > CANVAS_MAX}
                <div class="notice">
                  <Icon name="info" size={14} />
                  {choice.reason}.
                </div>
              {/if}
              <div class="gbody" class:with-paths={pathsOpen}>
                <div class="gcanvas">
                  {#if graphList}
                    <GraphListView
                      rows={graphRows}
                      plain
                      label="Drawn nodes"
                      lensColumns={lenses.columns}
                      selected={largeSelected}
                      onselect={(k) => (largeSelected = k)}
                      openLabel="Explore"
                      onopen={(k) => k.startsWith('<') && openIri(k.slice(1, -1))}
                    />
                  {:else if choice.renderer === 'webgl'}
                    <LargeGraphView
                      bind:this={largeView}
                      nodes={largePathNodes}
                      edges={largePathEdges}
                      {pathFocus}
                      still={pathBase === largeNodes && largeSettled}
                      onlayout={() => (largeSettled = true)}
                      selected={largeSelected}
                      label="Result graph"
                      onselect={(k) => {
                        largeSelected = k;
                        if (k) selection.set([k], 'the graph');
                        else selection.clear();
                      }}
                      onopen={(k) => (largeSelected = k)}
                      onfail={(reason) => {
                        webglReason = reason;
                        graphList = true;
                      }}
                      lens={lenses.encoding}
                      marked={largeMarked}
                      dimEmpty={selection.active}
                    />
                  {:else}
                    <GraphView
                      onfail={() => (graphList = true)}
                      lens={lenses.encoding}
                      marked={lensMarked}
                      highlight={selection.active ? selection.ids : null}
                      onselect={(id) => (id ? selection.set([id], 'the graph') : selection.clear())}
                      onedge={openWhyGraphEdge}
                      nodes={sameAsGraph.nodes}
                      edges={sameAsGraph.edges}
                      {pathFocus}
                      onmenu={(id, at) => (pathMenu = pickedOf(id) ? { id, ...at } : null)}
                      onexpand={(id) => id.startsWith('<') && openIri(id.slice(1, -1))}
                      emptyText={r.queryType === 'SELECT'
                        ? 'Pick subject and object columns to draw a graph'
                        : 'No triples to draw'}
                    />
                  {/if}
                  {#if pathMenu && choice.renderer !== 'webgl' && !graphList}
                    <div
                      class="node-menu"
                      role="menu"
                      aria-label="Node actions"
                      style="left: {pathMenu.x}px; top: {pathMenu.y}px"
                    >
                      <button
                        role="menuitem"
                        class="btn sm ghost"
                        onclick={() => openPaths({ from: pathMenu!.id })}>Paths from here</button
                      >
                      <button
                        role="menuitem"
                        class="btn sm ghost"
                        onclick={() => openPaths({ to: pathMenu!.id })}>Paths to here</button
                      >
                    </div>
                  {/if}
                  <LensLegend
                    results={lenses.results}
                    ds={outcome?.ds ?? ''}
                    selected={lensMarked ? lensPick : null}
                    onselect={(key) => (lensPick = key)}
                  />
                </div>
                {#if pathsOpen}
                  <aside class="gpaths" aria-label="Path finder">
                    {#key onBranch(outcome.ds, outcome.branch)}
                      <PathPanel
                        bind:this={pathPanel}
                        ds={onBranch(outcome.ds, outcome.branch)}
                        branch={outcome.branch ?? 'main'}
                        {prefixes}
                        at={(outcome.result && resultState(outcome.result)) ?? ''}
                        bind:from={pathFrom}
                        bind:to={pathTo}
                        bind:highlight={pathFocus}
                        onresult={showPaths}
                        onopenquery={(query, at) => {
                          // the new tab reads the dataset, branch and state the paths came from
                          const o = outcome;
                          addTab(query, 'Paths');
                          if (o) {
                            app.setDataset(o.ds);
                            app.queryBranch = !o.branch || o.branch === MAIN ? '' : o.branch;
                          }
                          app.queryAt = at;
                        }}
                        onclear={clearPaths}
                        onclose={closePaths}
                        onfit={fitPath}
                      />
                    {/key}
                  </aside>
                {/if}
              </div>
              {#if choice.renderer === 'webgl'}
                <div class="ghint faint">
                  {#if largeSelected}
                    Selected <span class="mono"
                      >{graph.nodes.find((n) => n.id === largeSelected)?.label}</span
                    >
                    {#if largeSelected.startsWith('<')}
                      <button
                        class="btn sm"
                        onclick={() => largeSelected && openIri(largeSelected.slice(1, -1))}
                        >Open in Explore</button
                      >
                    {/if}
                  {:else}
                    WebGL view. Click a node to select it and highlight its neighbours.
                  {/if}
                </div>
              {:else}
                <div class="ghint faint">
                  Double-click an IRI node to open it in Explore. Hover highlights its
                  neighbourhood.
                </div>
              {/if}
            </div>
          {:else if outcome.view === 'map'}
            <ResultMap
              vars={r.vars ?? []}
              rows={(mapDiff ? mapDiff.rows : r.rows) ?? []}
              marks={mapDiff?.marks}
              columns={mapColumns}
              {prefixes}
              onopen={openIri}
              ds={onBranch(outcome.ds, outcome.branch)}
              at={tableScope.at ?? ''}
              baseDs={mapDiff ? outcome.baseFrom?.ds : undefined}
              baseAt={mapDiff ? outcome.baseFrom?.at : undefined}
            />
          {:else if outcome.view === 'facets'}
            <div class="result-facets">
              <FacetPanel
                ds={onBranch(outcome.ds, outcome.branch)}
                within={facetWithin}
                setLabel={`values of ?${facetVarShown}`}
                at={tableScope.at ?? ''}
                {prefixes}
                drawn={facetDrawn}
                reasoning={outcome.reasoning}
                reasoningProfile={outcome.reasoningProfile}
                onmatch={facetMatch}
                onapply={applyFacets}
              >
                {#snippet header()}
                  <label class="row"
                    >Count the values of
                    <select
                      class="select sm"
                      aria-label="The variable whose values the facets count"
                      value={facetVarShown}
                      onchange={(e) => (facetVar = (e.currentTarget as HTMLSelectElement).value)}
                    >
                      {#each resultVars as v (v)}<option value={v}>?{v}</option>{/each}
                    </select></label
                  >
                  <span class="faint small"
                    >in every solution of the query, not only the rows shown</span
                  >
                {/snippet}
              </FacetPanel>
            </div>
          {:else if outcome.view === 'plan'}
            {#if r.meta.plan}
              <ExplainedPlan
                ds={onBranch(outcome.ds, outcome.branch)}
                query={outcome.query}
                plan={r.meta.plan}
                commit={r.meta.commit}
                {prefixes}
                onPattern={planOnPattern}
                onpattern={outcome.query ? (on) => (planOnPattern = on) : undefined}
                select={planSel}
                light={planPoint}
                onselectop={selectOperator}
                onhoverop={(id) => (planHover = id)}
                onclearop={() => (planSel = null)}
                profile={planProfile}
              />
            {:else}
              <div class="empty">The server did not return a plan for this query.</div>
            {/if}
          {:else if outcome.view === 'pattern' && outcome.query}
            {@const drawPlan = planOnPattern && !!r.meta.plan}
            <div class="result-pattern" class:with-plan={drawPlan && !isPhone}>
              <div class="result-pattern-main">
                <PatternPane
                  text={outcome.query}
                  readonly
                  phone={isPhone}
                  plan={drawPlan ? r.meta.plan : null}
                  planText={outcome.query}
                  planExecuted
                  planHeader={resultHeader(outcome)}
                  planSelected={planHover ?? planSel}
                  onplanselect={(id) => (planSel = id)}
                  onplanhover={(id) => (planPoint = id)}
                  onshowplan={isPhone ? (id) => showInPlan(id, 'result') : undefined}
                  planSwitch={r.meta.plan
                    ? { on: planOnPattern, set: (on) => (planOnPattern = on) }
                    : null}
                  onopen={() => {
                    setQuery(outcome!.query!);
                    patternOpen = true;
                    if (isPhone) phoneTab = 'pattern';
                  }}
                />
              </div>
              {#if drawPlan && !isPhone && r.meta.plan}
                <div class="result-pattern-tree">
                  <PlanView
                    plan={r.meta.plan}
                    {prefixes}
                    selected={planSel}
                    lit={planPoint ? new Set([planPoint]) : planSel ? new Set([planSel]) : null}
                    onselect={selectOperator}
                    onhover={(id) => (planHover = id)}
                    onclear={() => (planSel = null)}
                    footer={planProfile}
                  />
                </div>
              {/if}
            </div>
          {:else if outcome.view === 'raw'}
            <div class="raw">
              <div class="dl">
                <button class="btn sm" onclick={() => download()} disabled={downloading != null}>
                  <Icon name="download" size={13} /> Save received JSON
                </button>
                {#if outcome.replay}
                  {#if downloading}<button
                      class="btn sm"
                      onclick={() => downloadController?.abort()}
                      >Cancel download · {fmtBytes(downloaded)}</button
                    >{/if}
                  <span class="faint"
                    >Rerun at commit {outcome.replay.commit} without the display limit, up to {fmtBytes(
                      DOWNLOAD_BYTES,
                    )}</span
                  >
                  {#each downloadFormats(r) as f (f.label)}
                    <button
                      class="btn sm"
                      onclick={() => download(f)}
                      disabled={downloading != null}
                    >
                      {#if downloading === f.label}<span class="spinner"></span>{:else}<Icon
                          name="download"
                          size={13}
                        />{/if}
                      {f.label}
                    </button>
                  {/each}
                {/if}
                <span class="spacer"></span>
                <button class="btn sm ghost" onclick={copyRaw}
                  ><Icon name="copy" size={13} /> Copy JSON</button
                >
              </div>
              {#if outcome.replay}
                <div class="notice">
                  Reruns can differ for time-dependent expressions, external data or changed
                  settings. Save received JSON for the exact rows on this page.
                </div>
              {:else}
                <div class="notice">
                  Exact replay is unavailable. Save received JSON to keep these rows. Running again
                  starts a fresh query with the current settings.
                </div>
              {/if}
              {#if api.resultLength(r) > RAW_LIMIT}
                <div class="notice">
                  Previewing the first {RAW_LIMIT} rows. Save or copy JSON for all received rows.
                </div>
              {/if}
              <pre class="json mono">{rawJson}</pre>
            </div>
          {/if}
        {:else}
          <div class="empty"><span class="spinner"></span></div>
        {/if}
      </div>
    {/if}
    {#if answer && !(asking && asking.tabId === activeId)}
      {@const u = answer.usage}
      <div class="answer-bar small" aria-label="Answer feedback" role="group">
        {#if askedAnswer}
          <span
            class="mono faint"
            title={['The model that wrote the final query', ...routingLines(u)].join('\n')}
            >{askedAnswer}</span
          >
          {#if u?.smallModel}<span class="badge" title="A model with a small context window"
              >answered by a small model</span
            >{/if}
          {#if u?.escalations?.length}<span class="faint"
              >{u.escalations.length} escalation{u.escalations.length === 1 ? '' : 's'}</span
            >{/if}
        {/if}
        <span class="spacer"></span>
        {#if answer.feedback}
          <span class="faint">Feedback sent: {answer.feedback}</span>
        {:else}
          <button class="btn sm" onclick={() => void sendFeedback('accepted')}
            ><Icon name="check" size={12} /> Correct</button
          >
          <button class="btn sm" onclick={() => void sendFeedback('rejected')}
            ><Icon name="x" size={12} /> Not correct</button
          >
        {/if}
        {#if answer.mode === 'local' && !answer.global}
          <button
            class="btn sm"
            disabled={!!asking}
            onclick={() => answerFrom('global')}
            title="Ask again and answer from the dataset's community summaries"
            ><Icon name="sparkle" size={12} /> Answer from summaries</button
          >
        {/if}
        {#if u?.tryHarder}
          <button
            class="btn sm"
            onclick={tryHarder}
            title="Ask again, starting with the next model of the draft list"
            ><Icon name="zap" size={12} /> Try harder</button
          >
        {/if}
        {#if assistant?.summary && active.query.trim() && (active.query !== answer.original || (answer.summary && !answer.global && outcome?.status === 'done' && outcome.result && !answersResult))}
          <button
            class="btn sm"
            onclick={summarizeAgain}
            title="Run the query again and summarize its rows"
            ><Icon name="sparkle" size={12} /> Summarize again</button
          >
        {/if}
      </div>
    {/if}
  </section>
</div>

{#snippet serverCompare()}
  <button
    class="btn sm"
    disabled={outcome?.status !== 'done' || serverNow?.status === 'running'}
    title="Run the query at both commits on the server and list the rows that differ"
    onclick={() => void compareOnServer()}
  >
    {#if serverNow?.status === 'running'}<span class="spinner"></span>{/if}
    Compare on the server
  </button>
  {#if serverNow?.controller}<button class="btn sm" onclick={() => serverNow?.controller?.abort()}
      >Cancel comparison</button
    >{/if}
  {#if serverNow?.status === 'error'}
    <span class="error-text small">{serverNow.error}</span>
  {/if}
{/snippet}

{#snippet emptyWhy(diag: EmptyDiagnosis | undefined)}
  {#if diag?.state === 'loading'}
    <p class="faint small">
      <span class="spinner"></span> Checking why nothing matched…
    </p>
  {:else if diag?.state === 'done'}
    {@const why = emptyExplanation(diag.d)}
    {#if why}
      {@const dp = { ...prefixes, ...diag.d.prefixes }}
      <div class="why" role="note" aria-label="Why the result is empty">
        <p><strong>{why.headline}</strong></p>
        <p class="muted">{why.message}</p>
        {#if why.first}
          <p class="small">
            <span class="faint">First {why.first.kind} with no matches</span>
            <code class="mono">{why.first.text}</code>
          </p>
          {#if why.first.missing.length}
            <p class="small">
              <span class="faint">Not found in the data:</span>
              {#each why.first.missing as m, i (m)}{#if i},
                {/if}<span class="mono"><TermView term={parseCompact(m, dp)} prefixes={dp} /></span
                >{/each}
            </p>
          {/if}
          {#each why.first.issues as issue, i (i)}
            <p class="small warn-text"><Icon name="alert" size={12} /> {issue}</p>
          {/each}
        {/if}
      </div>
    {/if}
  {/if}
{/snippet}

{#if updatePreview}
  {#key updatePreview}
    {@const { ds: name, target, opener } = updatePreview}
    <ReviewedWrite
      ds={target}
      subject="Update of {active.title}"
      input={active.query}
      review={(signal) => reviewUpdate(name, target, signal)}
      read={(revision, { changes, signal, entailments, profile }) =>
        previewUpdate(
          target,
          active.query,
          revision,
          changes,
          signal,
          undefined,
          undefined,
          entailments,
          profile,
        )}
      label="Commit update"
      oncommit={(revision) => {
        const text = active.query;
        updatePreview = null;
        void run('editor', { text, revision });
      }}
      canWrite={mayWrite(name)}
      prefixes={app.prefixes(name)}
      {opener}
      onclose={() => (updatePreview = null)}
    />
  {/key}
{/if}

<Modal bind:open={liveOpen} title="Live results on main" width={800}>
  {#if ds}{#key JSON.stringify([ds, activeId, active.query])}<LiveQuery
        name={ds}
        query={active.query}
      />{/key}{/if}
</Modal>

<Modal
  bind:open={saveOpen}
  title={example ? 'Save as example' : 'Save as a stored query'}
  width={560}
>
  <p class="muted small">
    {example ? 'The query' : "The editor's query"} is saved on the server for /{saveTarget?.name}.
    Each run binds every parameter to a single value of its type, so a value can never change the
    query's shape. It is also available as an MCP tool.
  </p>
  <div class="save-form">
    <label class="field">
      <span class="small">Name</span>
      <input class="input" bind:value={saveName} placeholder="people-by-age" />
    </label>
    <label class="field">
      <span class="small">Description</span>
      <input class="input" bind:value={saveDescription} placeholder="What the query answers" />
    </label>
    {#if example}
      <label class="field">
        <span class="small">Example question</span>
        <input class="input" bind:value={example.question} placeholder="The question it answers" />
      </label>
      {#if example.proposals.length}
        <div class="small">Proposed parameters</div>
        <div class="param-rows proposals" aria-label="Proposed parameters">
          {#each example.proposals as p (p.iri)}
            <label class="row small">
              <input type="checkbox" bind:checked={p.use} />
              <span class="mono">?{p.name}</span>
            </label>
            <span class="faint small">iri</span>
            <span class="small proposal-value" title={p.iri}
              ><span class="mono">{p.term}</span>{#if p.label}
                <span class="faint">"{p.label}"</span>{/if}
              <span class="faint">· {p.type}</span></span
            >
          {/each}
        </div>
      {/if}
    {/if}
    {#if saveRows.length}
      <div class="small">Parameters</div>
      <div class="param-rows">
        {#each saveRows as r (r.name)}
          <label class="row small">
            <input type="checkbox" bind:checked={r.use} />
            <span class="mono">?{r.name}</span>
          </label>
          <select class="select sm" bind:value={r.type} disabled={!r.use}>
            {#each PARAM_TYPES as t (t)}<option value={t}>{t}</option>{/each}
          </select>
          <input
            class="input sm"
            bind:value={r.default}
            disabled={!r.use}
            placeholder="Default (leave empty to require a value)"
          />
        {/each}
      </div>
    {/if}
    {#each saveIssues as issue (issue)}<p class="err-text small">{issue}</p>{/each}
  </div>
  {#snippet actions()}
    <button class="btn" onclick={() => (saveOpen = false)}>Cancel</button>
    <button class="btn primary" onclick={saveStored} disabled={saving || saveIssues.length > 0}>
      Save
    </button>
  {/snippet}
</Modal>

<WhyDrawer
  ds={outcome ? onBranch(outcome.ds, outcome.branch) : (target ?? '')}
  target={whyTarget}
  {prefixes}
  onopen={openIri}
  onclose={() => (whyTarget = null)}
/>

<style>
  .page {
    flex: 1;
    display: grid;
    /* the tabs, the question and the toolbar, then the editor, the splitter and the
       results; a phone changes only the two variables, so the tracks stay in step when a
       row is added */
    --editor-row: var(--editor-h);
    --results-row: minmax(0, 1fr);
    grid-template-rows: auto auto auto var(--editor-row) 7px var(--results-row);
    /* without an explicit column, wide content (long editor lines, the plan table)
       stretches the grid past the viewport and the toolbar's Run button is clipped */
    grid-template-columns: minmax(0, 1fr);
    min-height: 0;
    height: 100%;
  }
  .qtabs-bar {
    display: flex;
    align-items: flex-end;
    min-width: 0;
    padding: var(--sp-2) var(--gutter) 0;
    background: var(--bg);
    border-bottom: 1px solid var(--border);
  }
  .qtabs {
    flex: 1 1 auto;
    min-width: 0;
    display: flex;
    align-items: flex-end;
    gap: var(--sp-half);
    margin-bottom: -1px;
    overflow-x: auto;
    overflow-y: hidden;
    scrollbar-width: none;
  }
  .qtabs::-webkit-scrollbar {
    display: none;
  }
  .qtabs-end {
    flex: none;
    display: flex;
    align-items: center;
    padding-left: var(--sp-1);
    background: var(--bg);
  }
  .qtab {
    flex: none;
    display: flex;
    align-items: center;
    height: calc(var(--ctl-h) + 1px);
    border: 1px solid transparent;
    border-radius: var(--r) var(--r) 0 0;
    color: var(--text-2);
    max-width: 220px;
  }
  .qtab:hover {
    background: var(--hover);
  }
  .qtab.active {
    background: var(--surface);
    border-color: var(--border);
    border-bottom-color: var(--surface);
    color: var(--text);
  }
  .qtab-btn {
    all: unset;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 0 4px 0 12px;
    height: 100%;
    font-weight: 500;
    cursor: pointer;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .qtab-x {
    all: unset;
    display: grid;
    place-items: center;
    flex: none;
    width: var(--target-size);
    height: var(--target-size);
    margin-right: var(--sp-1);
    border-radius: var(--r-sm);
    color: var(--text-3);
    cursor: pointer;
    opacity: 0;
  }
  .qtab:hover .qtab-x,
  .qtab.active .qtab-x,
  .qtab-x:focus-visible {
    opacity: 1;
  }
  .qtab-btn:focus-visible,
  .qtab-x:focus-visible,
  .qtabs-end .add:focus-visible {
    outline: 2px solid var(--focus-ring);
    outline-offset: -2px;
  }
  @media (pointer: coarse), (max-width: 760px) {
    .qtabs-bar {
      --ctl-h: calc(var(--target-size) + 1px);
      --ctl-h-sm: var(--target-size);
    }
    .qtab-x {
      opacity: 1;
    }
    .qtab {
      flex: none;
    }
    .qtabs-end .add {
      margin-bottom: 0;
    }
  }
  .qtab-x:hover {
    background: var(--active);
    color: var(--text);
  }
  .rename {
    width: 140px;
    margin: 0 6px 0 8px;
    height: var(--target-size);
    font: inherit;
    border: 1px solid var(--iri);
    border-radius: 4px;
    background: var(--surface);
    color: var(--text);
    padding: 0 4px;
  }
  .rid {
    margin-top: 6px;
    font-size: var(--fs-xs);
  }
  .rid .mono {
    user-select: all;
  }
  .err-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--danger);
  }
  .add {
    margin: 0 0 var(--sp-1) 0;
  }
  .toolstack {
    min-width: 0;
  }
  /* the branch, state, history, row limit and inferences, behind the Options button at
     every width; the button names the ones that differ from their defaults */
  .options {
    position: relative;
  }
  .run-options {
    gap: var(--sp-3);
    padding: var(--sp-3);
    min-width: 260px;
  }
  .run-options[hidden] {
    display: none;
  }
  .run-options .form-row {
    justify-content: space-between;
  }
  .opt-summary {
    max-width: 16em;
    overflow: hidden;
    text-overflow: ellipsis;
    font-size: var(--fs-xs);
    color: var(--spark-ink);
  }
  .options-toggle[aria-expanded='true'] :global(.icon:last-child) {
    transform: rotate(180deg);
  }
  .kind {
    font-size: var(--fs-xs);
    font-weight: 700;
    letter-spacing: 0.02em;
    padding: 2px 6px;
    border-radius: 4px;
    background: var(--surface-3);
    color: var(--text-2);
  }
  .kind[data-kind='UPDATE'] {
    background: var(--danger-soft);
    color: var(--danger);
  }
  .kind[data-kind='CONSTRUCT'],
  .kind[data-kind='DESCRIBE'] {
    background: color-mix(in srgb, var(--literal) 14%, transparent);
    color: var(--literal);
  }
  .target {
    font-size: var(--fs-sm);
  }
  .at input {
    width: 9.5em;
  }
  .at input.invalid {
    border-color: var(--danger);
  }
  .badge.past {
    background: color-mix(in srgb, var(--warn) 14%, transparent);
    color: var(--warn);
  }
  .saved {
    position: relative;
  }
  .menu-note {
    margin: 4px 8px;
  }
  .params {
    flex-basis: 100%;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    padding-top: 6px;
    border-top: 1px dashed var(--border);
    min-width: 0;
  }
  .param {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
  }
  .param .input {
    width: 140px;
    max-width: 40vw;
  }
  .save-form {
    display: grid;
    gap: 10px;
  }
  .qhead-slot {
    min-width: 0;
  }
  .clarify {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 14px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    background: var(--surface);
    font-size: var(--fs-sm);
  }
  .clarify-q {
    margin: 0;
    font-weight: 600;
    flex-basis: 100%;
  }
  .choices {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 14px;
  }
  .choices label {
    display: inline-flex;
    gap: 4px;
    align-items: center;
    cursor: pointer;
  }
  .ask-failure {
    border-bottom: 1px solid var(--border);
  }
  .answer-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 10px;
    padding: 6px 12px;
    border-top: 1px solid var(--border);
    background: var(--surface);
  }
  .link-notice {
    border-bottom: 1px solid var(--border);
  }
  .menu-head {
    padding: 8px 8px 2px;
    border-top: 1px solid var(--border);
    margin-top: 4px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }
  .menu-scroll {
    display: grid;
    max-height: 240px;
    overflow: auto;
  }
  .one-line {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .suggestion {
    display: grid;
    gap: 4px;
    padding: 6px 8px;
    border-radius: 4px;
  }
  .suggestion:hover {
    background: var(--hover);
  }
  .s-text {
    font-weight: 500;
    overflow-wrap: anywhere;
  }
  .s-actions {
    display: flex;
    gap: 4px;
  }
  .proposal-value {
    overflow-wrap: anywhere;
  }
  .why {
    display: grid;
    gap: 4px;
    max-width: 640px;
    text-align: left;
    padding: 10px 12px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
  }
  .why p {
    margin: 0;
  }
  .warn-text {
    color: var(--warn);
  }
  .field {
    display: grid;
    gap: 4px;
  }
  .param-rows {
    display: grid;
    grid-template-columns: auto auto minmax(0, 1fr);
    gap: 6px 8px;
    align-items: center;
  }
  .err-text {
    color: var(--danger);
    margin: 0;
  }
  .menu {
    width: 320px;
  }
  .format-group {
    position: relative;
    display: flex;
  }
  .format-group .format {
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
  }
  .format-group .format-more {
    border-top-left-radius: 0;
    border-bottom-left-radius: 0;
    border-left: none;
    min-width: var(--target-size);
    padding: 0 var(--sp-1);
  }
  .format-menu {
    width: auto;
    white-space: nowrap;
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
  .editor-wrap {
    min-height: 0;
    min-width: 0;
    background: var(--surface);
    display: flex;
  }
  .editor-cell {
    flex: 1;
    min-width: 0;
    min-height: 0;
  }
  .pattern-cell {
    flex: 0 0 var(--pattern-w);
    max-width: calc(100% - 240px);
    min-width: 0;
    min-height: 0;
    border-left: 1px solid var(--border);
  }
  .vsplit {
    flex: 0 0 6px;
    cursor: col-resize;
    background: var(--surface-2);
    border-left: 1px solid var(--border);
  }
  .vsplit:hover {
    background: var(--surface-3);
  }
  .result-facets {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    max-width: 720px;
    width: 100%;
  }
  .result-pattern {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .result-pattern-main {
    flex: 1;
    min-height: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
  }
  .result-pattern.with-plan {
    flex-direction: row;
  }
  .result-pattern-tree {
    width: min(42%, 520px);
    min-height: 0;
    overflow: auto;
    border-left: 1px solid var(--border);
    display: flex;
    flex-direction: column;
  }
  .splitter {
    cursor: row-resize;
    background: var(--surface-2);
    border-top: 1px solid var(--border);
    border-bottom: 1px solid var(--border);
    position: relative;
  }
  .splitter::after {
    content: '';
    position: absolute;
    left: 50%;
    top: 2px;
    width: 32px;
    height: 2px;
    margin-left: -16px;
    border-radius: 1px;
    background: var(--border-strong);
  }
  .splitter:hover {
    background: var(--surface-3);
  }
  .results {
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--surface);
  }
  .empty > .row {
    flex-wrap: wrap;
    justify-content: center;
    --ctl-h-sm: var(--target-size);
  }
  .rbar {
    display: flex;
    align-items: center;
    gap: var(--sp-3);
    padding: 0 var(--gutter);
    border-bottom: 1px solid var(--border);
    min-height: 38px;
    flex-wrap: wrap;
  }
  .diffbar {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px 8px;
    padding: 5px var(--gutter);
    border-bottom: 1px solid var(--border);
    background: var(--surface-2);
    font-size: var(--fs-sm);
  }
  .diffbar .chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    height: 22px;
    padding: 0 9px;
    border: 1px solid var(--border);
    border-radius: 11px;
    background: var(--surface);
    color: var(--text);
    font: inherit;
    font-size: var(--fs-sm);
    cursor: pointer;
  }
  .diffbar .chip.on {
    background: var(--spark-soft);
    border-color: var(--spark);
  }
  .diffbar .plus {
    color: var(--added);
    font-weight: 700;
  }
  .diffbar .minus {
    color: var(--removed);
    font-weight: 700;
  }
  .rbody {
    flex: 1;
    min-height: 0;
    position: relative;
    display: flex;
    flex-direction: column;
  }
  .rbody > :global(*) {
    flex: 1;
    min-height: 0;
  }
  .pad {
    padding: 14px;
    flex: none !important;
  }
  .stopped {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }
  .why-plan {
    flex: 1;
    min-height: 320px;
    border-top: 1px solid var(--border);
  }
  .notice {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 12px;
    font-size: var(--fs-sm);
    color: var(--text-2);
    background: var(--surface-2);
    border-bottom: 1px solid var(--border);
    flex: none !important;
  }
  .notice.warn {
    color: var(--warn);
    background: color-mix(in srgb, var(--warn) 8%, var(--surface));
  }
  .badge.commit {
    font-family: var(--font-mono);
    font-weight: 500;
    margin-right: 10px;
  }
  .receipt {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .timing {
    display: flex;
    align-items: center;
    gap: 10px;
    font-size: var(--fs-xs);
    color: var(--text-2);
  }
  .tbar {
    display: flex;
    width: 120px;
    height: 6px;
    border-radius: 3px;
    overflow: hidden;
    background: var(--surface-3);
  }
  .tbar span {
    min-width: 2px;
  }
  .tlegend {
    display: flex;
    gap: 10px;
    align-items: center;
    font-variant-numeric: tabular-nums;
  }
  .tlegend i {
    display: inline-block;
    width: 7px;
    height: 7px;
    border-radius: 2px;
    margin-right: 4px;
  }
  .tlegend strong {
    color: var(--text);
    font-size: var(--fs-sm);
  }
  .ask {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 6px;
  }
  .ask-val {
    font-family: var(--font-mono);
    font-size: 40px;
    font-weight: 600;
    color: var(--danger);
  }
  .ask-val.yes {
    color: var(--ok);
  }
  .graph-view {
    display: flex;
    flex-direction: column;
  }
  .gopts {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 14px;
    padding: 6px 12px;
    border-bottom: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .check {
    gap: 5px;
    cursor: pointer;
  }
  .check.disabled {
    opacity: 0.5;
  }
  .gbody {
    flex: 1;
    min-height: 0;
    display: flex;
    position: relative;
  }
  .gcanvas {
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
    /* the lens legend docks in its corner */
    position: relative;
  }
  .gpaths {
    width: min(380px, 42%);
    min-height: 0;
    display: flex;
    flex-direction: column;
    border-left: 1px solid var(--border);
  }
  .node-menu {
    position: absolute;
    z-index: 20;
    display: grid;
    padding: 4px;
    background: var(--surface);
    border: 1px solid var(--border-strong);
    border-radius: 6px;
    box-shadow: var(--shadow-pop);
  }
  .node-menu .btn {
    justify-content: flex-start;
  }
  @media (max-width: 760px) {
    .gpaths {
      position: absolute;
      left: 0;
      right: 0;
      bottom: 0;
      width: auto;
      z-index: 15;
      max-height: 85%;
      border-left: 0;
      border-top: 1px solid var(--border-strong);
      border-radius: 12px 12px 0 0;
      box-shadow: var(--shadow-overlay);
      background: var(--surface);
    }
  }
  .ghint {
    padding: 4px 12px;
    font-size: var(--fs-xs);
    border-top: 1px solid var(--border);
  }
  .raw {
    display: flex;
    flex-direction: column;
  }
  .dl {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    flex-wrap: wrap;
    font-size: var(--fs-sm);
  }
  .json {
    flex: 1;
    margin: 0;
    padding: 12px 14px;
    overflow: auto;
    font-size: 12px;
    line-height: 1.5;
    color: var(--text-2);
    min-height: 0;
  }
  .explain {
    display: grid;
    grid-template-columns: minmax(260px, 34%) 1fr;
    min-height: 0;
  }
  .algebra {
    display: flex;
    flex-direction: column;
    border-right: 1px solid var(--border);
    min-height: 0;
  }
  .algebra pre {
    flex: 1;
    margin: 0;
    padding: 12px;
    overflow: auto;
    font-size: 12px;
    color: var(--text);
  }
  .sub-head {
    padding: 8px 12px;
    font-weight: 600;
    border-bottom: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .explain-plan {
    min-height: 0;
    min-width: 0;
  }
  /* a phone: the toolbar wraps and its buttons land anywhere, so the menus hang from the
     toolbar's right edge instead of their button's, which could put them off screen */
  @media (max-width: 760px) {
    .rbar > .tabs {
      flex-basis: 100%;
    }
    .rbar > .spacer {
      display: none;
    }
    .opt-summary {
      max-width: 7em;
    }
    /* the wrapped toolbar and the editor would leave the results a sliver of a short
       screen: they get a fixed share of it, and the page scrolls down to them */
    .page {
      flex: none;
      height: auto;
      --editor-row: min(var(--editor-h), 40vh);
      --results-row: max(320px, 70vh);
    }
    .toolbar {
      position: relative;
    }
    .toolbar-end {
      flex-wrap: wrap;
      min-width: 0;
    }
    /* the Text and Pattern tabs over the same query */
    .editor-wrap.with-pattern {
      flex-direction: column;
    }
    .phone-tabs {
      display: flex;
      gap: 2px;
      border-bottom: 1px solid var(--border);
    }
    .phone-tabs .tab {
      flex: 1;
      min-height: 44px;
    }
    .phone-pattern .editor-cell {
      display: none;
    }
    .pattern-cell {
      flex: 1;
      max-width: none;
      border-left: none;
    }
    .page:has(.phone-pattern) {
      --editor-row: max(420px, 65vh);
    }
    .saved,
    .options,
    .format-group {
      position: static;
    }
    .toolbar :global(.dropdown-menu) {
      left: var(--gutter);
      right: var(--gutter);
      width: auto;
      max-width: none;
    }
  }
  /* below the large width the endpoint stays in the kind's tooltip and History, Pattern and
     Format keep their icons and tooltips, so the tools keep one row */
  @media (max-width: 1199px) {
    .target,
    .toolbar-group:first-child + .toolbar-sep {
      display: none;
    }
    .toolbar .lbl {
      position: absolute;
      width: 1px;
      height: 1px;
      overflow: hidden;
      clip: rect(0 0 0 0);
      white-space: nowrap;
    }
  }
  .badge.comparison {
    background: var(--surface-2);
    color: var(--text-2);
  }
  .badge.comparison.pos {
    color: var(--ok);
    background: var(--ok-soft);
  }
  @media (max-width: 900px) {
    .explain {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: 200px minmax(0, 1fr);
    }
    .tlegend span {
      display: none;
    }
  }
</style>
