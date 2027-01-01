<script lang="ts">
  import { comparisonProof } from '$lib/classification-read';
  import { iriForm } from '$lib/iri-form.svelte';
  // The ontology editor (docs/specs/U12-ontology-workbench/SPEC.md, "Ontology editor UI"):
  // the class, property and individual trees of a graph's ontology, an entity's frame and
  // its usage, the header, and the inferred class tree beside the asserted one. Every edit
  // is a dry run first and then one commit on the branch the page works on, with If-Match
  // naming the commit the page shows. The session's undo stack undoes the editor's commits
  // by reverting them, which restores exactly the triples each commit changed, and the
  // change feed refreshes the views when a commit lands.
  import { useAskContext, useAskTarget } from '$lib/ask-thread.svelte';
  import { shortLabel } from '$lib/graph';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { onMount, tick, untrack } from 'svelte';
  import { SvelteMap } from 'svelte/reactivity';
  import * as api from '$lib/api';
  import { preferredLabel } from '$lib/rendering';
  import ClassificationFrame from '$components/ClassificationFrame.svelte';
  import InferredTreeView from '$components/InferredTree.svelte';
  import MaterializedFrame from '$components/MaterializedFrame.svelte';
  import ReasoningTelemetry from '$components/ReasoningTelemetry.svelte';
  import UnsatDebugger from '$components/UnsatDebugger.svelte';
  import WhyDrawer, { type WhyDrawerTarget } from '$components/WhyDrawer.svelte';
  import {
    buildClassJustificationInputs,
    classJustificationScopeNotice,
    collectAssertedLevelCoverage,
    diffNodeBadge,
    edgeKey,
    parentsFromChildrenMap,
    mergeHierarchyDiff,
    type HierarchyViewMode,
  } from '$lib/reasoning-ux';
  import { ExplicitClassification } from '$lib/explicit-classification.svelte';
  import { InferredPins } from '$lib/inferred-read';
  import type { InferredKind } from '$lib/inferred-tree.svelte';
  import { app, toasts } from '$lib/app.svelte';
  import { localPolicy } from '$lib/workbench/catalog';
  import Reservation from '$lib/workbench/Reservation.svelte';
  import { auth } from '$lib/auth.svelte';
  import { branchAccess } from '$lib/workbench/access.svelte';
  import { callerSessionKey } from '$lib/auth';
  import { branchParam, MAIN, onBranch } from '$lib/branches';
  import { WorkbenchSide } from '$lib/workbench-side.svelte';
  import { EditSession, startSessionBranch } from '$lib/edit-session.svelte';
  import { fmtCount, fmtInt } from '$lib/format';
  import { fetchHierarchy, fetchIndividuals, type Name, type TreeKind } from '$lib/browse';
  import { searchEntities, inferenceNotice } from '$lib/workbench/search';
  import Review from '$lib/workbench/Review.svelte';
  import { selectionPath, withSelection } from '$lib/workbench/path';
  import { IndividualTree, isGroup, groupIri } from '$lib/individual-tree.svelte';
  import { filteredTree, LEVEL_LIMIT, LevelTree, scrollToRow } from '$lib/level-tree.svelte';
  import { LabelBatch } from '$lib/label-batch';
  import { useCommands, usePageSearch, useProvider } from '$lib/launcher.svelte';
  import { branchProvider } from '$lib/palette.svelte';
  import {
    ancestorsOf,
    describeAxiom,
    annotationAssertion,
    buildTree,
    dlQuery,
    resolveManchesterName,
    DL_ANSWERS,
    declaration,
    entityName,
    filterTree,
    iriName,
    KIND_LABEL,
    KIND_SINGULAR,
    labelsOf,
    manchester,
    mintIri,
    ONTOLOGY_GRAPHS,
    ontologyAxioms,
    ontologyEntities,
    ontologyKindLabels,
    classificationNote,
    consistencyInfo,
    inferredNodeStatus,
    ontologyLabelsFor,
    ontologyEntity,
    ontologyHead,
    ontologySummary,
    RDFS_LABEL,
    renameUpdate,
    savePolicy,
    taxonomyTree,
    TREE_KINDS,
    underParent,
    usedQuery,
    validIri,
    validLang,
    opAxioms,
    parseManchester,
    type AxiomInput,
    type AxiomJson,
    type AxiomItem,
    type DlAnswer,
    type DlQueryResult,
    type DlReasoning,
    type EntityKind,
    type ManchesterProblem,
    type ParseAs,
    type IriPolicy,
    type Lit,
    type Op,
    type OntologyHead,
    type OntologySummary,
    type Selection,
  } from '$lib/ontology';
  import Icon from '$components/Icon.svelte';
  import ManchesterEditor from '$components/ManchesterEditor.svelte';
  import type { NameOption } from '$lib/manchester-complete';
  import Modal from '$components/Modal.svelte';
  import RenameIriModal from '$components/RenameIriModal.svelte';
  import WorkbenchContextBar from '$components/WorkbenchContextBar.svelte';
  import WorkbenchSessionActions from '$components/WorkbenchSessionActions.svelte';
  import WorkbenchSideErrors from '$components/WorkbenchSideErrors.svelte';
  import WorkbenchStatusBanners from '$components/WorkbenchStatusBanners.svelte';
  import { validateRenameIri } from '$lib/workbench';
  import OntoFrame from '$components/OntoFrame.svelte';
  import OntoFrameHeader from '$components/OntoFrameHeader.svelte';
  import OntoHeader from '$components/OntoHeader.svelte';
  import { Button } from '$components/ui/button';
  import * as DropdownMenu from '$components/ui/dropdown-menu';
  import * as Sheet from '$components/ui/sheet';
  import * as Tabs from '$components/ui/tabs';
  import OntoPreview from '$components/OntoPreview.svelte';
  import OntoTree from '$components/OntoTree.svelte';
  import EditorHistory from '$components/EditorHistory.svelte';
  import AxiomHistory from '$lib/workbench/AxiomHistory.svelte';
  import EntityHistory from '$components/EntityHistory.svelte';
  import Discussions from '$components/Discussions.svelte';
  import WatchButton from '$components/WatchButton.svelte';
  import BulkEdit from '$components/BulkEdit.svelte';
  import OntoPatterns from '$components/OntoPatterns.svelte';
  import { PatternCommitCoordinator, patternCommitToast } from '$lib/ontology-patterns';
  import OntoImports from '$components/OntoImports.svelte';
  import PresenceBadges from '$components/PresenceBadges.svelte';
  import {
    canEditFrame,
    frameMountKey,
    coeditBaseCommit,
    startCoeditRoom,
    type CoeditEditor,
    type CoeditMergeTarget,
    type CoeditRoomHandle,
  } from '$lib/coedit';
  import { isDiscussionGraph } from '$lib/discussions';
  import TreeCrumbs from '$components/TreeCrumbs.svelte';

  import { routes, type OntologyTab } from '$lib/routes';

  type Tab = OntologyTab | 'review';

  const PRIMARY_TABS: [Tab, string][] = [
    ['tree', 'Entities'],
    ['axioms', 'Axioms'],
    ['review', 'Review'],
    ['discussions', 'Discussions'],
  ];

  const TOOL_TABS: [Tab, string][] = [
    ['imports', 'Imports'],
    ['patterns', 'Patterns'],
    ['bulk', 'Bulk edits'],
    ['dlquery', 'DL query'],
  ];

  const EXTRA_TOOL_TABS: [Tab, string][] = [['history', 'History']];

  const ALL_TOOL_TABS: [Tab, string][] = [...TOOL_TABS, ...EXTRA_TOOL_TABS];

  const KNOWN_TABS = new Set<string>([
    ...PRIMARY_TABS.map(([id]) => id),
    ...ALL_TOOL_TABS.map(([id]) => id),
    'header',
  ]);

  let mobileSheetOpen = $state(false);
  async function mobileUndoRedo(redo = false) {
    mobileSheetOpen = false;
    await tick();
    if (redo) session.redoLast();
    else session.undoLast();
  }

  // --- the URL's state ---------------------------------------------------------------
  const q = $derived(page.url.searchParams);
  const name = $derived(q.get('ds') ?? app.current ?? '');
  const branch = $derived(branchParam(q.get('branch')));
  const access = branchAccess(
    () => name,
    () => branch,
  );
  const target = $derived(onBranch(name, branch));
  const graph = $derived(q.get('graph') || null);
  // `imports=0` excludes the imported axioms from every view (spec U12, import resolution)
  const withImports = $derived(q.get('imports') !== '0');
  const sel: Selection = $derived({ graph, imports: withImports });
  // the page's primary views (`Entities`, `Axioms`, `Review`, `Discussions`) plus `Tools`
  const tab = $derived<Tab>(
    ((raw) => {
      if (raw === 'header') return 'axioms';
      if (raw === 'dl') return 'dlquery';
      return raw && KNOWN_TABS.has(raw) ? (raw as Tab) : 'tree';
    })(q.get('tab')),
  );
  const activeToolLabel = $derived(ALL_TOOL_TABS.find(([id]) => id === tab)?.[1] ?? null);
  const primaryTabValue = $derived(PRIMARY_TABS.some(([id]) => id === tab) ? tab : '');
  /** The tree's entity kind, a control at the top of the tree rather than a second tab row. */
  const kind = $derived<EntityKind>(
    (TREE_KINDS as string[]).includes(q.get('kind') ?? '')
      ? (q.get('kind') as EntityKind)
      : 'Class',
  );
  /** The entity kind of the tree, when the page shows it. */
  const kindTab = $derived<EntityKind | null>(tab === 'tree' ? kind : null);
  const selected = $derived(q.get('iri'));
  const view = $derived(
    (['usage', 'history', 'discussion'] as const).find((v) => v === q.get('view')) ?? 'frame',
  );
  const hierarchyParam = $derived(q.get('hierarchy'));
  const hierarchyMode = $derived<HierarchyViewMode>(
    hierarchyParam === 'diff'
      ? 'diff'
      : hierarchyParam === 'inferred' || q.get('inferred') === '1'
        ? 'inferred'
        : 'asserted',
  );
  const inferredOn = $derived(hierarchyMode !== 'asserted');
  let whyTarget = $state<WhyDrawerTarget | null>(null);
  $effect(() => {
    void target;
    void graph;
    void withImports;
    void importsRev;
    void summary?.commit;
    whyTarget = null;
  });
  const inferredKind = $derived<InferredKind | null>(
    kindTab && ['Class', 'ObjectProperty', 'DataProperty', 'NamedIndividual'].includes(kindTab)
      ? (kindTab as InferredKind)
      : null,
  );
  const prefixes = $derived(app.prefixes(name));
  // the entity on screen is the context of a question asked from the Ask drawer
  useAskContext(() =>
    selected
      ? {
          kind: 'entity',
          iri: selected,
          label: shortLabel(selected, prefixes),
          type: 'resource',
        }
      : null,
  );
  useAskTarget(() => ({ branch }));

  function withParams(over: Record<string, string | null>) {
    const p = new URLSearchParams(page.url.search);
    if (!p.get('ds') && name) p.set('ds', name);
    for (const [k, v] of Object.entries(over)) {
      if (v == null || v === '') p.delete(k);
      else p.set(k, v);
    }
    return routes.ontology(p.get('ds') ?? name, Object.fromEntries(p));
  }
  const nav = (over: Record<string, string | null>, replace = false) =>
    goto(withParams(over), { replace, reset: false });

  $effect(() => {
    if (name && name !== app.current && app.datasets.some((d) => d.name === name))
      app.setDataset(name);
    if (name) void app.loadPrefixes(name);
  });

  // --- what the page read -------------------------------------------------------------
  // the head of the ontology, read from the index without mapping it (ROADMAP item 735): its
  // header, entity counts, graphs and imports head the page and feed the views
  let summary = $state<OntologyHead | null>(null);
  // the full summary, whose axiom counts and diagnostics map the whole ontology, read only for
  // the Header tab or when asked
  // the full summary and the last failure, each with the key of the head they belong to: its
  // target, graph, imports switch, import map revision and commit, and the scope of the read in
  // flight, which holds through the head's next read whatever commit that read lands on
  let full = $state<{ key: string; summary: OntologySummary } | null>(null);
  let fullLoadingScope = $state<string | null>(null);
  let fullError = $state<{ key: string; error: Error } | null>(null);
  let fullSeq = 0;
  const inferredPins = $derived(
    new InferredPins(JSON.stringify([target, graph, sel.imports, summary?.commit])),
  );
  let etag = $state<string | null>(null);
  let loadError = $state<api.ApiError | Error | null>(null);
  let loading = $state(false);
  // What the page reads is what its views show (ROADMAP item 725): the summary when it
  // opens, the levels of the tree on screen, the labels of the names it draws, and the
  // lists of entities only when a picker or completion needs them.
  /** The entities of the kinds listed so far, for the pickers. */
  let entities = $state<Map<EntityKind, string[]>>(new Map());
  /** The kinds whose list was read, or skipped for being longer than `LIST_MAX`. */
  let listed = $state<Set<EntityKind>>(new Set());
  /** The kinds too long to list: their names are found by the server's search. */
  let bigKinds = $state<Set<EntityKind>>(new Set());
  /** The labels the views know. A name read since the page opened is added in place. */
  const labels = new SvelteMap<string, Lit[]>();
  /** All languages in the selected graph; hierarchy reads also include imported graphs. */
  const graphLabels = new Map<string, Lit[]>();
  /** The current language's authoritative hierarchy names, including imported labels. */
  const hierarchyNames = new Set<string>();
  /** A failed read of the lists is not tried again until the person asks for a list anew. */
  let listFailed = $state(false);
  /** The most entities of a kind that the pickers list. A longer kind is searched instead. */
  const LIST_MAX = 5_000;
  /** The kinds the pickers and completion list. */
  const PICKER_KINDS: EntityKind[] = [
    'Class',
    'ObjectProperty',
    'DataProperty',
    'AnnotationProperty',
    'NamedIndividual',
    'Datatype',
  ];
  // a discussion graph is not an ontology even if a comment's text were to declare one
  const side = new WorkbenchSide(ONTOLOGY_GRAPHS, (g) => !isDiscussionGraph(g));
  const graphs = $derived(side.graphs);
  const branchList = $derived(side.branches);
  /** The commit the views show, which a change after it makes stale. */
  let shown = 0;
  /** The target whose first read the views show, which the change feed waits for. */
  let loadedTarget: string | null = null;
  // whoami reports grants on main. A named branch needs its own head read
  // before opening a stream, which checks access to the selected graph.
  const branchSession = $derived(branch ? callerSessionKey(auth.who) : null);
  const branchScope = $derived(branchSession ? { target, graph, session: branchSession } : null);
  let readableBranch = $state.raw<typeof branchScope>(null);
  /**
   * The latest request of each loader. An answer to an older one, such as a read of the
   * graph or dataset the page showed before, is dropped.
   */
  let loadSeq = 0;
  let frameSeq = 0;

  const langs = $derived(iriForm.languages);
  /** The name of `iri` as a tree draws it: the tree's own levels carry the labels. */
  const treeName = (iri: string) => entityName(iri, labels, prefixes, langs);
  /** A local batch never replaces the hierarchy's choice over its wider import scope. */
  function addLabels(more: Map<string, Lit[]>) {
    for (const [s, l] of more) {
      graphLabels.set(s, l);
      if (!hierarchyNames.has(s)) labels.set(s, l);
    }
  }
  const batch = new LabelBatch(
    (iris) => ontologyLabelsFor(target, sel, iris),
    (m) => addLabels(m),
  );
  /** The name of `iri`, reading its label when the views name it for the first time. */
  const nameOf = (iri: string) => {
    if (iriForm.mode === 'label' && !labels.get(iri)?.length) batch.want(iri);
    return treeName(iri);
  };
  /** The short forms the hierarchy route gives, such as GO:0008150, as the browse pages show them. */
  let shortForms = $state<Map<string, string>>(new Map());
  const subOf = (iri: string) =>
    iriForm.mode === 'label' && labels.get(iri)?.length
      ? (shortForms.get(iri) ?? iriName(iri, prefixes))
      : null;

  // the summary on screen was read before the imports changed, and its next read is due
  let summaryStale = $state(false);
  async function loadAll() {
    const t = target;
    const s = sel;
    if (!name) return;
    const scope = branchScope;
    const my = ++loadSeq;
    loading = true;
    try {
      // the head alone: its counts head the page, and the tree reads its own levels
      const r = await ontologyHead(t, s);
      if (my !== loadSeq) return;
      // what was read for the commit before is read again when a view needs it, and what the
      // first summary of a scope arrives beside, such as the labels of the tree, is kept
      if (loadedTarget === t && shown !== r.summary.commit) resetLazy();
      summary = r.summary;
      summaryStale = false;
      etag = r.etag;
      shown = r.summary.commit;
      loadedTarget = t;
      readableBranch = scope;
      loadError = null;
    } catch (e) {
      if (my === loadSeq) {
        loadError = e as Error;
        if (e instanceof api.ApiError && [401, 403, 404].includes(e.status)) readableBranch = null;
      }
    } finally {
      if (my === loadSeq) loading = false;
    }
  }

  /**
   * Read the full summary of the head on screen. A summary of a newer commit reads the head
   * again, so the page never shows the counts of two commits.
   */
  async function loadFull() {
    const key = headKey;
    const head = summary;
    if (!name || !head || !key) return;
    const t = target;
    const s = { ...sel };
    const scope = scopeKey();
    const my = ++fullSeq;
    fullLoadingScope = scope;
    fullError = null;
    try {
      const r = await ontologySummary(t, s);
      if (my !== fullSeq) return;
      full = { key: JSON.stringify([scope, r.summary.commit]), summary: r.summary };
      if (r.summary.commit !== head.commit) {
        // a newer commit: the head is read again, and the read stays pending until it lands
        await loadAll();
        if (my !== fullSeq) return;
        // a head that failed or moved on is not paired with this summary, and the failure
        // waits for Count the axioms instead of reading again by itself
        if (headKey && full?.key !== headKey)
          fullError = {
            key: headKey,
            error: new Error('The ontology changed while its axioms were counted.'),
          };
      }
    } catch (e) {
      if (my === fullSeq) fullError = { key, error: e as Error };
    } finally {
      if (my === fullSeq) fullLoadingScope = null;
    }
  }
  /** Forget the full summary, which belongs to a scope the page left. */
  function forgetFull() {
    full = null;
    fullError = null;
    fullLoadingScope = null;
    fullSeq++;
  }
  /** The scope the page reads: target, graph, imports switch and import map revision. */
  const scopeKey = () => JSON.stringify([target, sel.graph ?? null, sel.imports, importsRev]);
  /** The key of the head on screen, or `null` while a new scope's head is read. */
  const headKey = $derived(
    summary && !summaryStale ? JSON.stringify([scopeKey(), summary.commit]) : null,
  );
  /** The full summary when it was read for the head on screen. */
  const fullShown = $derived(full && headKey && full.key === headKey ? full.summary : null);
  const fullLoading = $derived(headKey != null && fullLoadingScope === scopeKey());
  const fullFailed = $derived(fullError && fullError.key === headKey ? fullError.error : null);
  $effect(() => {
    if (tab !== 'axioms' || !headKey) return;
    // a read of this scope in flight, its head's next read included, records its own outcome
    if (fullShown || fullLoadingScope === scopeKey() || fullError?.key === headKey) return;
    untrack(() => void loadFull());
  });

  /** Forget the lists and labels read, which belong to a commit or graph the page left. */
  function resetLazy() {
    batch.reset();
    labels.clear();
    graphLabels.clear();
    hierarchyNames.clear();
    entities = new Map();
    listed = new Set();
    bigKinds = new Set();
    listFailed = false;
    listSeq++;
  }
  let listSeq = 0;

  /**
   * Read the entities of `kinds` that the pickers and completion list, once for each kind.
   * A kind with more than `LIST_MAX` entities is not listed: the server's search finds its
   * names as they are typed. The labels of the kinds read come in one query.
   */
  async function ensureKinds(kinds: EntityKind[]) {
    if (!summary || summaryStale) return;
    const want = kinds.filter((k) => !listed.has(k));
    if (!want.length) return;
    const my = listSeq;
    const t = target;
    const s = sel;
    const counts = summary.entities as Partial<Record<EntityKind, number>>;
    const big = want.filter((k) => (counts[k] ?? 0) > LIST_MAX);
    const read = want.filter((k) => !big.includes(k));
    listed = new Set([...listed, ...want]);
    if (big.length) bigKinds = new Set([...bigKinds, ...big]);
    if (!read.length) return;
    try {
      const [ents, more] = await Promise.all([
        ontologyEntities(t, s, read),
        ontologyKindLabels(t, s, read).catch(() => new Map<string, Lit[]>()),
      ]);
      if (my !== listSeq) return;
      const next = new Map(entities);
      const byKind = new Map<EntityKind, string[]>();
      for (const e of ents.entities) byKind.set(e.kind, [...(byKind.get(e.kind) ?? []), e.iri]);
      for (const k of read)
        next.set(k, [...new Set([...(next.get(k) ?? []), ...(byKind.get(k) ?? [])])]);
      entities = next;
      addLabels(more);
      batch.know(more.keys());
    } catch {
      // the pickers stay empty, and the next need the person creates reads the lists again
      if (my === listSeq) {
        listed = new Set([...listed].filter((k) => !read.includes(k)));
        listFailed = true;
      }
    }
  }

  const loadSide = () => side.load(name, branch);

  $effect(() => {
    void target;
    void graph;
    untrack(() => {
      // a preview belongs to the target and graph it ran on
      summary = null;
      forgetFull();
      shown = 0;
      loadedTarget = null;
      // the names, lists and levels of the scope before are another scope's, and a read of a
      // tree not on screen must not bring them back
      resetLazy();
      for (const lt of levelTrees.values()) lt.drop();
      individualLevel.drop();
      explicit.clear();
      explicit.resetOptions();
      session.reset(`sparkles.onto.undo.${target}|${graph ?? ''}`);
      void loadSide();
    });
  });

  let signedInBranch = false;
  $effect(() => {
    void target;
    void graph;
    // A different session needs its own branch read. A refreshed caller in the
    // same session keeps the room and its pending retry schedule.
    if (branch && !branchSession && !auth.error) return;
    untrack(() => {
      // Expiry and logout publish the anonymous caller before login mounts.
      // Do not reopen the outgoing page's branch during that transition.
      if (branch && signedInBranch && auth.enabled && !auth.signedIn) return;
      signedInBranch = !!branch && auth.signedIn;
      void loadAll();
    });
  });

  // Including or excluding the imported axioms, or a change of the import map, reads every
  // view again and keeps the undo stack. A map change keeps the commit, so the views'
  // identities carry `importsRev` as well as the switch.
  let importsRev = $state(0);
  function rereadImports() {
    // the summary stays on screen until its next read lands, so the Imports tab keeps its
    // form state; the reset below forgets what the views read
    summaryStale = true;
    forgetFull();
    loadedTarget = null;
    resetLazy();
    for (const lt of levelTrees.values()) lt.drop();
    individualLevel.drop();
    explicit.clear();
    void loadAll();
  }
  let importsShown: string | null = null;
  $effect(() => {
    const w = `${withImports}\u0000${importsRev}`;
    untrack(() => {
      if (importsShown !== null && importsShown !== w) rereadImports();
      importsShown = w;
    });
  });

  // --- trees ---------------------------------------------------------------------------
  let filter = $state('');
  const searchInferences = $derived(q.get('inferences') === 'true');
  let searchStatus = $state('');
  const searchAt = $derived(q.get('at') || null);
  $effect(() => {
    void target;
    void graph;
    void searchInferences;
    void searchAt;
    void filter;
    searchStatus = '';
  });
  let opened = $state<Record<string, Set<string>>>({});
  const openSet = (key: string) => opened[key] ?? new Set<string>();
  function toggle(key: string, id: string) {
    const s = new Set(openSet(key));
    if (s.has(id)) s.delete(id);
    else s.add(id);
    opened = { ...opened, [key]: s };
  }
  // --- the class and property trees, one level at a time (item 607) ----------------------
  // The hierarchy route reads a level from the store's indexes, so these trees are whole
  // however large the ontology, where the capped listings above stop at 50,000 entries.
  const LEVEL_KIND: Partial<Record<EntityKind, TreeKind>> = {
    Class: 'class',
    ObjectProperty: 'objectProperty',
    DataProperty: 'dataProperty',
    AnnotationProperty: 'annotationProperty',
  };
  /** The labels the hierarchy answers carry, merged into the page's labels. */
  function takeNames(nodes: Name[]) {
    for (const n of nodes) {
      if (n.label?.trim()) {
        hierarchyNames.add(n.iri);
        labels.set(n.iri, [
          { '@value': n.label, ...(n.labelLang ? { '@language': n.labelLang } : {}) },
        ]);
      } else {
        hierarchyNames.delete(n.iri);
        labels.set(n.iri, graphLabels.get(n.iri) ?? []);
        // A blank literal can rank ahead of usable literals in the server's choice.
        if (n.label != null && !graphLabels.has(n.iri)) batch.want(n.iri);
      }
    }
    // A missing label is known absent; a blank literal may have usable alternatives.
    batch.know(nodes.filter((n) => n.label == null).map((n) => n.iri));
    const forms = nodes.filter((n) => n.shortForm && !shortForms.has(n.iri));
    if (forms.length)
      shortForms = new Map([...shortForms, ...forms.map((n) => [n.iri, n.shortForm!] as const)]);
  }
  const levelTrees = new Map<EntityKind, LevelTree>(
    Object.entries(LEVEL_KIND).map(([k, kind]) => [
      k as EntityKind,
      new LevelTree(
        (q) =>
          fetchHierarchy(
            target,
            { ...sel, at: summary ? `commit:${summary.commit}` : null },
            {
              kind,
              iri: q.iri,
              ancestors: q.ancestors,
              limit: q.ancestors ? 1 : LEVEL_LIMIT,
              offset: q.offset,
              lang: langs,
            },
          ),
        takeNames,
      ),
    ]),
  );
  const individualLevel = new IndividualTree(
    (q, signal) =>
      fetchIndividuals(
        target,
        sel,
        {
          ...q,
          at: q.at ?? (summary ? `commit:${summary.commit}` : undefined),
          lang: langs,
        },
        signal,
      ),
    takeNames,
  );
  function individualName(id: string): string {
    return id === '@untyped' ? 'Untyped' : treeName(groupIri(id) ?? id);
  }
  function individualSub(id: string): string | null {
    return id === '@untyped' ? null : subOf(groupIri(id) ?? id);
  }
  function individualSelect(id: string) {
    if (isGroup(id)) {
      toggle('NamedIndividual', id);
      if (openSet('NamedIndividual').has(id)) void individualLevel.load(id);
    } else nav({ iri: id });
  }
  /** The level tree of the tab, when its kind has a hierarchy. */
  const level = $derived(kindTab ? (levelTrees.get(kindTab) ?? null) : null);
  // a new target, graph or commit reads the open levels again, of the tree on screen now and
  // of each other tree when its tab opens
  let levelEpoch = $state(0);
  const levelRead = new Map<EntityKind, number>();
  // The tree reads at once, without waiting for the summary, which on a large ontology takes
  // longer than the first level. A later commit reads the levels again.
  let levelScope = '';
  let levelContext = '';
  let levelCommit: number | null = null;
  $effect(() => {
    const context = `${target}\u0000${graph ?? ''}`;
    const scope = `${context}\u0000${langs.join(',')}\u0000${withImports}\u0000${importsRev}`;
    const commit = summary?.commit ?? null;
    untrack(() => {
      if (scope !== levelScope) {
        batch.reset();
        hierarchyNames.clear();
        labels.clear();
        if (context !== levelContext) {
          graphLabels.clear();
        } else {
          for (const [s, l] of graphLabels) labels.set(s, l);
          batch.know(graphLabels.keys());
        }
        levelContext = context;
        for (const lt of levelTrees.values()) lt.drop();
        individualLevel.drop();
        levelScope = scope;
        levelCommit = commit;
        levelEpoch++;
      } else if (commit != null && commit !== levelCommit) {
        const first = levelCommit == null;
        levelCommit = commit;
        if (!first) {
          // a read of a tree not on screen, begun for the commit before, must not land
          for (const lt of levelTrees.values()) lt.drop();
          individualLevel.drop();
          levelEpoch++;
        }
      }
    });
  });
  $effect(() => {
    const epoch = levelEpoch;
    const k = kindTab;
    const lt = k === 'NamedIndividual' ? individualLevel : level;
    // Individuals keep the summary-first opening and anchor every page to its commit.
    if (k === 'NamedIndividual' && summary?.commit == null) return;
    if (!k || !lt || !epoch || levelRead.get(k) === epoch) return;
    levelRead.set(k, epoch);
    untrack(() => lt.reset(openSet(k)));
  });
  function toggleLevel(k: EntityKind, id: string) {
    toggle(k, id);
    if (openSet(k).has(id)) void levelTrees.get(k)?.load(id);
  }
  // a filter reads the search's hits of the tab's kind and their ancestors
  let filtered = $state<{
    text: string;
    tree: ReturnType<typeof filteredTree>;
    pending?: boolean;
    error?: string;
    absent?: boolean;
    resultLabels?: Map<string, Lit[]>;
    inferred?: boolean;
  } | null>(null);
  // the dataset, branch and graph the filtered tree was read in
  let filteredIn = '';
  $effect(() => {
    const text = filter.trim();
    const k = kindTab;
    const kind = k === 'NamedIndividual' ? 'individual' : k ? LEVEL_KIND[k] : undefined;
    // the scope is read here, where the effect tracks it, not in the timer below
    const scopeTarget = target;
    const scopeGraph = graph;
    const scopeImports = withImports;
    void importsRev;
    const individualCommit = k === 'NamedIndividual' ? (summary?.commit ?? null) : null;
    const at = searchAt ?? (individualCommit == null ? null : 'commit:' + individualCommit);
    const inferences = searchInferences;
    const unrestricted = !access.restricted;
    const scope = `${scopeTarget}\u0000${scopeGraph ?? ''}\u0000${scopeImports}\u0000${importsRev}\u0000${langs.join(',')}\u0000${individualCommit ?? ''}`;
    if (scope !== filteredIn) {
      // another dataset, branch or graph must not keep showing the last scope's hits
      filteredIn = scope;
      filtered = null;
    }
    if (!kind || text.length < 2 || (kind === 'individual' && individualCommit == null)) {
      filtered = null;
      return;
    }
    filtered = { text, tree: filteredTree([]), pending: true };
    const ctl = new AbortController();
    const t = setTimeout(async () => {
      try {
        if (ctl.signal.aborted) return;
        const r = await searchEntities(scopeTarget, text, {
          kind: [kind],
          at,
          inferences,
          limit: 20,
          graph: scopeGraph,
          imports: scopeImports,
          signal: ctl.signal,
        });
        if (ctl.signal.aborted) return;
        searchStatus = inferences ? inferenceNotice(r) : '';
        const materialized =
          inferences &&
          unrestricted &&
          kind !== 'annotationProperty' &&
          r.inferences?.included === true &&
          r.inferences.stale === false;
        let inferred = false;
        let fallback = false;
        async function expand<T>(read: (include: boolean) => Promise<T>) {
          if (materialized) {
            try {
              const value = await read(true);
              inferred = true;
              return value;
            } catch (e) {
              if (ctl.signal.aborted || !(e instanceof api.ApiError) || e.status === 401) throw e;
              fallback = true;
            }
          }
          return read(false);
        }
        const resultLabels = searchAt || inferences ? new Map<string, Lit[]>() : undefined;
        function collect(nodes: Name[]) {
          if (!resultLabels) return takeNames(nodes);
          for (const n of nodes)
            if (n.label?.trim())
              resultLabels.set(n.iri, [{ '@value': n.label, '@language': n.labelLang ?? '' }]);
        }
        if (kind === 'individual') {
          const results = await Promise.allSettled(
            r.results.map((h) =>
              expand((include) =>
                fetchIndividuals(
                  scopeTarget,
                  { graph: scopeGraph, imports: scopeImports, inferences: include },
                  {
                    iri: h.iri,
                    at: at ?? undefined,
                    lang: langs,
                  },
                  ctl.signal,
                ),
              ),
            ),
          );
          if (ctl.signal.aborted) return;
          if (fallback) searchStatus += ' Some matches use asserted memberships.';
          const pages: Awaited<ReturnType<typeof fetchIndividuals>>[] = [];
          const errors: string[] = [];
          let absent = false;
          for (const result of results) {
            if (result.status === 'rejected') {
              if (result.reason instanceof api.ApiError && result.reason.status === 404)
                absent = true;
              else errors.push(api.errorMessage(result.reason));
            } else if (result.value.commit !== (searchAt ? r.commit : individualCommit)) {
              errors.push('A matching entity was read from another revision.');
            } else pages.push(result.value);
          }
          const ids = new Set<string>();
          const edges: [string, string][] = [];
          for (const p of pages) {
            collect([
              ...p.groups.flatMap((g) => (g.type ? [g.type] : [])),
              ...p.individuals.flatMap((i) => [i, ...i.types]),
            ]);
            for (const i of p.individuals) {
              ids.add(i.iri);
              for (const g of p.groups) {
                const key = g.type ? '@type:' + g.type.iri : '@untyped';
                ids.add(key);
                edges.push([i.iri, key]);
              }
            }
          }
          filtered = {
            text,
            tree: buildTree(ids, edges),
            resultLabels,
            inferred,
            absent,
            ...(errors.length
              ? { error: `Some matching entities could not be read. ${errors[0]}` }
              : {}),
          };
          return;
        }
        const paths = await Promise.allSettled(
          r.results.map((h) =>
            expand((include) =>
              fetchHierarchy(
                scopeTarget,
                {
                  graph: scopeGraph,
                  imports: scopeImports,
                  at: at ?? (inferences ? 'commit:' + r.commit : null),
                  inferences: include,
                },
                { kind, iri: h.iri, ancestors: true, limit: 1 },
                ctl.signal,
              ),
            ),
          ),
        );
        if (ctl.signal.aborted) return;
        if (fallback) searchStatus += ' Some matches use asserted paths.';
        const answers: Awaited<ReturnType<typeof fetchHierarchy>>[] = [];
        const errors: string[] = [];
        for (const path of paths) {
          if (path.status === 'rejected') errors.push(api.errorMessage(path.reason));
          else if ((at || inferences) && path.value.commit !== r.commit)
            errors.push('A matching entity was read from another revision.');
          else {
            const a = path.value;
            collect([...(a.node ? [a.node] : []), ...(a.ancestors?.nodes ?? [])]);
            answers.push(a);
          }
        }
        filtered = {
          text,
          tree: filteredTree(answers),
          resultLabels,
          inferred,
          ...(errors.length
            ? { error: 'Some matching entities could not be read. ' + errors[0] }
            : {}),
        };
      } catch (e) {
        if (!ctl.signal.aborted)
          filtered = { text, tree: filteredTree([]), error: api.errorMessage(e) };
      }
    }, 200);
    return () => {
      clearTimeout(t);
      ctl.abort();
    };
  });

  let path = $state.raw(new Map<string, string[]>());
  function rowsOf(parent = '') {
    return withSelection(level?.children(parent) ?? [], path.get(parent));
  }
  // Reveal the named path directly, independent of the sibling page cursor.
  $effect(() => {
    const iri = selected,
      k = kindTab,
      lt = level,
      commit = summary?.commit;
    const t = target,
      scope = { ...sel, at: commit == null ? null : 'commit:' + commit },
      lang = langs;
    void levelEpoch;
    path = new Map();
    if (!iri || !k || commit == null) return;
    const ctl = new AbortController();
    const signal = ctl.signal;
    async function reveal() {
      if (!iri || !k) return [];
      if (k === 'NamedIndividual')
        return individualLevel.reveal(iri, {
          signal,
          read: async (q, s) => {
            try {
              return await fetchIndividuals(t, scope, { ...q, lang }, s);
            } catch (e) {
              if (q.iri && e instanceof api.ApiError && e.status === 404) ctl.abort();
              throw e;
            }
          },
        });
      // A loaded root needs no ancestor lookup. A late response for that row
      // would scroll back over subsequent keyboard navigation.
      if (!lt || lt.roots().includes(iri)) return [];
      const answer = await fetchHierarchy(
        t,
        scope,
        { kind: LEVEL_KIND[k], iri, ancestors: true, limit: 1, lang },
        signal,
      );
      if (signal.aborted || answer.commit !== commit || !answer.node) return [];
      const nodes = [answer.node, ...(answer.ancestors?.nodes ?? [])];
      takeNames(nodes);
      // Keep disclosure controls for selected rows outside the sibling page.
      const counts = { ...lt.counts };
      for (const node of nodes) counts[node.iri] = node.children;
      lt.counts = counts;
      const shown = selectionPath(answer, iri);
      path = shown;
      const ancestors = [...shown.keys()].filter(Boolean);
      await Promise.all(ancestors.map((id) => lt.load(id, { signal })));
      return ancestors;
    }
    untrack(
      () =>
        void reveal()
          .then((anc) => {
            if (signal.aborted) return;
            const cur = openSet(k);
            if (!anc.every((a) => cur.has(a)))
              opened = { ...opened, [k]: new Set([...cur, ...anc]) };
            scrollToRow(iri);
          })
          .catch((error) => {
            if (!signal.aborted && lt && !(error instanceof api.ApiError && error.status === 404))
              lt.error = api.errorMessage(error);
          }),
    );
    return () => ctl.abort();
  });

  // the lists that the pickers and completion read: the page reads them once an entity, the
  // header, the DL query or the create dialog needs them, and not when it opens
  let needKey = '';
  $effect(() => {
    const need =
      !!selected || tab === 'axioms' || tab === 'dlquery' || tab === 'bulk' || createOpen;
    const key = `${selected ?? ''}\u0000${tab}\u0000${createOpen}`;
    const missing = PICKER_KINDS.some((k) => !listed.has(k));
    const failed = listFailed;
    // a summary kept on screen while the imports are read again has the old counts, which
    // must not decide which kinds are too large to list
    const ready = !!summary && !summaryStale;
    untrack(() => {
      // another need is a new try
      if (key !== needKey) {
        needKey = key;
        if (failed) {
          listFailed = false;
          return;
        }
      }
      if (need && ready && missing && !failed) void ensureKinds(PICKER_KINDS);
    });
  });
  // --- the inferred tree ---------------------------------------------------------------
  const explicit = new ExplicitClassification();
  const classification = $derived(explicit.classification);
  const comparisonWhy = $derived(comparisonProof(target, sel, summary?.commit, classification));
  const classifyError = $derived(explicit.error);
  const classifying = $derived(explicit.classifying);
  const parsedDeadline = $derived(explicit.parsedDeadline);
  const classifyOptions = $derived(explicit.options);
  async function classify() {
    if (!summary) return;
    await explicit.run(target, sel, summary.commit);
  }
  // Reading/toggling the tree, including inferred=1, never starts classification.
  $effect(() => {
    void target;
    void graph;
    void withImports;
    void importsRev;
    void summary?.commit;
    untrack(() => explicit.clear());
    return () => explicit.abort();
  });
  const inferred = $derived(classification ? taxonomyTree(classification) : null);
  const inferredIncomplete = $derived(new Set(classification?.incomplete ?? []));
  const inferredConsistency = $derived(
    classification
      ? consistencyInfo(
          classification.consistency,
          classification.consistent,
          classification.partial,
        )
      : null,
  );
  const inferredIriName = (iri: string) => {
    if (iriForm.mode !== 'label') return iri;
    explicit.wantLabel(iri);
    return preferredLabel(explicit.labels.get(iri), langs) ?? iri;
  };
  const inferredName = (id: string) => {
    const cs = inferred?.classesOf.get(id) ?? [];
    return cs.length ? cs.map(inferredIriName).join(' ≡ ') : id;
  };
  const inferredKeep = $derived(
    inferred && filter.trim() ? filterTree(inferred.tree, inferredName, filter) : null,
  );
  const inferredParents = (iri: string) => {
    const n = inferred?.nodeOf.get(iri);
    if (!n || !inferred) return [];
    return (inferred.tree.parents.get(n) ?? []).flatMap((p) => inferred.classesOf.get(p) ?? []);
  };
  // Build asserted parent map and loaded-subtree coverage from the lazy Class LevelTree.
  // A root traversal never proves dataset-wide asserted coverage because the browse endpoint
  // can omit disconnected cycles or return only ontology-declared roots, so `assertedComplete`
  // stays `false` and unseen nodes/edges stay `'unknown'` instead of being falsely marked
  // `+inferred` or falsely promoted to root causes.
  const assertedClassInfo = $derived.by(() => {
    const lv = level;
    if (!lv || kindTab !== 'Class') {
      return collectAssertedLevelCoverage(null);
    }
    const frame =
      frameFor && frameCommit === summary?.commit
        ? {
            iri: frameFor,
            superClasses: frameItems.flatMap(({ axiom }) =>
              axiom.type === 'SubClassOf' &&
              axiom.subClass === frameFor &&
              typeof axiom.superClass === 'string'
                ? [axiom.superClass]
                : [],
            ),
          }
        : null;
    return collectAssertedLevelCoverage(lv, frame);
  });
  // Known disjoint partner classes for the currently loaded entity frame.
  const knownDisjoints = $derived.by(() => {
    const map = new Map<string, string[]>();
    if (!frameItems.length) return map;
    for (const { axiom } of frameItems) {
      if (axiom.type === 'DisjointClasses' && Array.isArray(axiom.classes)) {
        const named = axiom.classes.filter((c): c is string => typeof c === 'string');
        for (const c of named) {
          const others = named.filter((x) => x !== c);
          if (others.length) {
            map.set(c, [...new Set([...(map.get(c) ?? []), ...others])]);
          }
        }
      }
    }
    return map;
  });
  const mergedDiff = $derived(
    kindTab === 'Class' && classification
      ? mergeHierarchyDiff({
          mode: hierarchyMode,
          assertedParents: assertedClassInfo.parents,
          assertedChildrenLoaded: assertedClassInfo.loadedParents,
          assertedParentsKnown: assertedClassInfo.knownChildren,
          assertedComplete: false,
          classification,
          disjoints: knownDisjoints,
        })
      : null,
  );
  // Search the cached labels and the server's search hits. Sorting or filtering
  // a large level must not schedule a label request for every member.
  const diffName = (id: string) =>
    iriForm.mode === 'label'
      ? (preferredLabel(explicit.labels.get(id), langs) ?? treeName(id))
      : id;
  const diffTree = $derived.by(() => {
    const d = mergedDiff;
    if (!d || hierarchyMode !== 'diff') return null;
    return {
      roots: d.roots,
      children: d.children,
      nodes: new Set(d.meta.keys()),
      parents: parentsFromChildrenMap(d.roots, d.children),
    };
  });
  const diffKeep = $derived(
    filter.trim() && diffTree ? filterTree(diffTree, diffName, filter) : null,
  );
  function diffBadge(id: string, parent: string | null) {
    return diffNodeBadge(
      mergedDiff?.meta.get(id),
      'diff',
      parent ? mergedDiff?.edgeOrigin.get(edgeKey(parent, id)) : undefined,
    );
  }
  function setHierarchyMode(mode: HierarchyViewMode) {
    if (mode === 'asserted') {
      void nav({ inferred: null, hierarchy: null });
    } else if (mode === 'inferred') {
      void nav({ inferred: '1', hierarchy: null });
    } else {
      void nav({ inferred: '1', hierarchy: 'diff' });
    }
  }
  $effect(() => {
    const iri = selected;
    const inf = inferred;
    if (!iri || !inf) return;
    const n = inf.nodeOf.get(iri);
    if (!n) return;
    const anc = ancestorsOf(inf.tree, n);
    untrack(() => {
      const cur = openSet('inferred');
      if (anc.every((a) => cur.has(a))) return;
      opened = { ...opened, inferred: new Set([...cur, ...anc]) };
    });
  });

  // --- the selected entity ---------------------------------------------------------------
  let frameItems = $state<AxiomItem[]>([]);
  let frameCommit = $state<number | null>(null);
  let frameKinds = $state<EntityKind[]>([]);
  let frameError = $state<string | null>(null);
  let frameMissing = $state(false);
  let frameFor = $state<string | null>(null);
  let frameScope = '';
  let framePending: { key: string; promise: Promise<void> } | null = null;
  let frameAbort: AbortController | null = null;
  async function loadFrame() {
    const iri = selected;
    const t = target;
    const commit = summary?.commit;
    const selection = { ...sel };
    const scope = JSON.stringify([t, selection.graph, selection.imports, importsRev]);
    if (!iri || commit == null) {
      frameSeq++;
      frameAbort?.abort();
      framePending = null;
      frameItems = [];
      frameKinds = [];
      frameFor = null;
      frameCommit = null;
      frameMissing = false;
      return;
    }
    const key = JSON.stringify([scope, iri, commit]);
    if (frameScope === scope && frameFor === iri && frameCommit === commit) return;
    if (framePending?.key === key) return framePending.promise;
    const my = ++frameSeq;
    frameAbort?.abort();
    const abort = new AbortController();
    frameAbort = abort;
    if (frameScope !== scope || frameFor !== iri) {
      frameFor = null;
      frameCommit = null;
      frameMissing = false;
    }
    frameError = null;
    const pending = { key, promise: Promise.resolve() };
    framePending = pending;
    pending.promise = (async () => {
      try {
        const [report, ax] = await Promise.all([
          ontologyEntity(t, selection, iri, abort.signal, `commit:${commit}`),
          ontologyAxioms(
            t,
            selection,
            { about: iri, assertions: true, cap: 5_000, at: `commit:${commit}` },
            abort.signal,
          ).catch((e) => {
            if (e instanceof api.ApiError && e.status === 404)
              return { axioms: [], total: 0, truncated: false };
            throw e;
          }),
        ]);
        if (my !== frameSeq) return;
        frameKinds = report?.kinds ?? [];
        frameItems = ax.axioms;
        frameCommit = commit;
        frameScope = scope;
        frameFor = iri;
        frameMissing = !report;
        frameError = report ? null : 'The ontology neither declares nor uses this IRI.';
      } catch (e) {
        if (my === frameSeq) {
          frameMissing = false;
          frameError = api.errorMessage(e);
        }
      } finally {
        if (framePending === pending) framePending = null;
        if (frameAbort === abort) frameAbort = null;
      }
    })();
    return pending.promise;
  }
  $effect(() => () => {
    frameSeq++;
    frameAbort?.abort();
  });
  $effect(() => {
    void selected;
    void target;
    void graph;
    void withImports;
    void importsRev;
    void summary?.commit;
    untrack(() => void loadFrame());
  });
  /** The kind the frame shows: the tab's when the entity has it. */
  const frameKind = $derived<EntityKind>(
    kindTab && frameKinds.includes(kindTab)
      ? kindTab
      : (frameKinds.find((k) => k !== 'Datatype') ?? frameKinds[0] ?? 'Class'),
  );
  const options = (k: EntityKind) =>
    (k === 'Datatype'
      ? [...(entities.get('Datatype') ?? []), ...XSD_TYPES]
      : (entities.get(k) ?? [])
    ).map((iri) => ({
      iri,
      name: nameOf(iri),
    }));
  const XSD_TYPES = [
    'string',
    'boolean',
    'integer',
    'decimal',
    'double',
    'float',
    'date',
    'dateTime',
    'anyURI',
    'gYear',
  ].map((t) => `http://www.w3.org/2001/XMLSchema#${t}`);
  const annotationProperties = $derived(entities.get('AnnotationProperty') ?? []);
  /** The names that Manchester fields complete: labels and prefixed names of every kind. */
  const completionNames = $derived.by(() => {
    const out: NameOption[] = [];
    for (const k of [...TREE_KINDS, 'Datatype'] as EntityKind[])
      for (const iri of k === 'Datatype'
        ? [...(entities.get('Datatype') ?? []), ...XSD_TYPES]
        : (entities.get(k) ?? [])) {
        const kind = KIND_SINGULAR[k];
        const shown = nameOf(iri);
        out.push({ name: shown, iri, kind });
        const short = iriName(iri, prefixes);
        if (short !== shown) out.push({ name: short, iri, kind });
      }
    return out;
  });
  const names = () => completionNames;
  /** Ranked completion also finds synonyms outside the local display vocabulary. */
  async function searchNames(word: string, signal: AbortSignal): Promise<NameOption[]> {
    const r = await searchEntities(target, word, {
      at: searchAt,
      inferences: searchInferences,
      limit: 20,
      graph,
      imports: withImports,
      signal,
    });
    if (!signal.aborted) searchStatus = searchInferences ? inferenceNotice(r) : '';
    return r.results.map((h) => ({
      name: h.label ?? h.shortForm ?? iriName(h.iri, prefixes),
      iri: h.iri,
      kind: h.kinds[0] ?? 'entity',
    }));
  }
  const parse = (text: string, as: ParseAs) => parseManchester(target, sel, text, as);

  // --- the DL query --------------------------------------------------------------------
  let dlText = $state('');
  let dlAnswers = $state<DlAnswer[]>(DL_ANSWERS.map(([k]) => k));
  let dlReasoning = $state<DlReasoning>('auto');
  let dlResult = $state<DlQueryResult | null>(null);
  let dlProblem = $state<ManchesterProblem | null>(null);
  let dlError = $state<string | null>(null);
  let dlBusy = $state(false);
  /**
   * The query text the answers or the problem shown are for, with the commit the page
   * showed and the dataset, branch and graph it read.
   */
  let dlRan = $state<{ text: string; commit: number | null; scope: string } | null>(null);
  let dlSeq = 0;
  /** The run in flight: its scope and the query the address held when it started. */
  let dlPending: { scope: string; url: string | null } | null = null;
  const dlScope = () => `${target}\u0000${JSON.stringify(sel)}`;
  /** Forget the run in flight, whose answer no longer fits the page. */
  function dropDl() {
    dlSeq++;
    dlPending = null;
    dlBusy = false;
  }
  async function runDl(text = dlText) {
    // the text is sent as it is, so that a problem's span fits the editor's text
    if (!text.trim()) return;
    const my = ++dlSeq;
    const scope = dlScope();
    const commit = summary?.commit ?? null;
    dlPending = { scope, url: q.get('dl') };
    dlBusy = true;
    dlError = null;
    try {
      const r = await dlQuery(target, sel, {
        expression: text,
        answers: dlAnswers,
        reasoning: dlReasoning,
      });
      if (my !== dlSeq || dlScope() !== scope) return;
      dlPending = null;
      if (r.ok) {
        dlResult = r.result;
        dlProblem = null;
      } else {
        dlProblem = r.problem;
        dlResult = null;
      }
      dlRan = { text, commit, scope };
      // each query run is a step of the history, so that Back shows the one before
      if (q.get('dl') !== text) void nav({ dl: text });
    } catch (e) {
      if (my === dlSeq) dlError = api.errorMessage(e);
    } finally {
      if (my === dlSeq) dlBusy = false;
    }
  }
  // a link to the tab with a query runs it and shows it in the editor, and a commit the
  // views show, or another dataset, branch or graph, runs it again
  $effect(() => {
    const text = q.get('dl');
    const commit = summary?.commit;
    const scope = dlScope();
    untrack(() => {
      // Back, another query in the address or another scope makes the run in flight moot
      if (dlPending && (dlPending.scope !== scope || dlPending.url !== text)) dropDl();
      if (dlRan && dlRan.scope !== scope) {
        dlResult = null;
        dlProblem = null;
      }
    });
    if (tab !== 'dlquery' || !text || commit == null) return;
    untrack(() => {
      if (dlRan && dlRan.text === text && dlRan.commit === commit && dlRan.scope === scope) return;
      if (dlRan && dlRan.scope !== scope) {
        dlResult = null;
        dlProblem = null;
      }
      if (!dlRan || dlRan.text !== text) dlText = text;
      void runDl(text);
    });
  });
  /** A reason or note of the server, which is a clause, as a sentence. */
  const sentence = (t: string) =>
    t ? t[0].toUpperCase() + t.slice(1) + (/[.!?]$/.test(t) ? '' : '.') : t;
  function toggleAnswer(k: DlAnswer, on: boolean) {
    dlAnswers = DL_ANSWERS.map(([a]) => a).filter((a) => (a === k ? on : dlAnswers.includes(a)));
  }
  const usageGroups = $derived.by(() => {
    const g = new Map<string, AxiomItem[]>();
    for (const it of frameItems) g.set(it.type, [...(g.get(it.type) ?? []), it]);
    return [...g].sort((a, b) => a[0].localeCompare(b[0]));
  });
  const mentionedBy = (it: AxiomItem) => {
    const out = new Set<string>();
    const walk = (v: unknown) => {
      if (typeof v === 'string') {
        if (v !== selected && validIri(v) && v.includes('/')) out.add(v);
      } else if (Array.isArray(v)) v.forEach(walk);
      else if (v && typeof v === 'object')
        for (const [k, x] of Object.entries(v)) if (k !== 'type' && k !== 'kind') walk(x);
    };
    walk(it.axiom);
    return [...out];
  };

  // --- access and the session -------------------------------------------------------------
  const currentBranch = $derived(branchList.find((b) => b.name === (branch ?? MAIN)));
  const canWrite = $derived(access.can('write'));
  const protectedBranch = $derived(!!currentBranch?.protected);
  const readonly = $derived(!canWrite || protectedBranch || !!searchAt);
  /** The name a comment records as its creator. */
  const commenter = $derived(auth.who?.principal?.name ?? auth.who?.principal?.kind ?? 'anonymous');
  let sessionError = $state<string | null>(null);
  async function startSession() {
    sessionError = null;
    try {
      const n = await startSessionBranch(name, {
        from: branch,
        branches: branchList,
        user: auth.who?.principal?.name,
        prefix: 'onto',
        note: 'ontology editing session',
      });
      await nav({ branch: n });
    } catch (e) {
      sessionError = api.errorMessage(e);
    }
  }

  // --- edits, previews and the undo stack ---------------------------------------------------
  let previewPin = $state.raw<{
    op: Op;
    target: string;
    sel: Selection;
    etag: string;
    head: number | null;
    frameContext: string | null;
    coedit: CoeditMergeTarget | null;
  } | null>(null);
  const frameContext = $derived(
    JSON.stringify([target, sel.graph, sel.imports, importsRev, selected]),
  );
  const frameSource = $derived(
    JSON.stringify([
      target,
      sel.graph,
      sel.imports,
      importsRev,
      selected,
      frameKind,
      frameCommit,
      frameMissing,
    ]),
  );
  const session = new EditSession({
    reload: async () => {
      await loadAll();
      await loadFrame();
    },
    staleText: 'Another commit landed since the editor read the ontology.',
  });
  $effect(() => {
    if (session.previewOpen && mobileSheetOpen) mobileSheetOpen = false;
  });
  /**
   * A comment, resolve or reopen committed `seq`: an ordinary commit of the branch, which
   * moves the head the next edit names, so the views read it again. Undo leaves it alone.
   */
  const discussed = (seq: number | null) => {
    if (seq != null) session.own.add(seq);
    void loadAll();
  };

  let pageMounted = true;
  onMount(() => () => {
    pageMounted = false;
  });
  let patternPendingTargets = $state<ReadonlySet<string>>(new Set());
  const patternCommit = new PatternCommitCoordinator({
    onCommitted: (submittedTarget, seq, notice, res, handledInTab) => {
      if (!pageMounted || submittedTarget !== target) return;
      discussed(seq);
      const toast = patternCommitToast(res, notice, handledInTab);
      if (toast) toasts.push(toast.kind, toast.title, toast.detail);
    },
    onDetachedError: (submittedTarget, e) => {
      if (!pageMounted || submittedTarget !== target) return;
      toasts.push('error', 'Pattern apply failed', api.errorMessage(e));
    },
    onPendingChange: (pending) => {
      if (pageMounted) patternPendingTargets = pending;
    },
  });
  /**
   * Preview `op`. `selection` is the graphs the edit reads and writes, the page's own unless
   * the edit was planned from another reading, as a bulk edit is from the graph alone.
   */
  const edit = (
    op: Op,
    label: string,
    after?: () => void,
    fromFrame: string | null = null,
    selection: Selection = sel,
    coedit: CoeditMergeTarget | null = null,
  ): boolean => {
    // an edit names the commit the summary read, which a large ontology's summary may still be reading
    if (readonly || !etag) {
      toasts.push('info', 'The ontology is still being read', 'Try again in a moment.');
      return false;
    }
    const origin = { target, sel: { ...selection }, etag, head: summary?.commit ?? null };
    session.edit(op, label, after);
    previewPin = { ...origin, op: session.previewOp!, frameContext: fromFrame, coedit };
    return true;
  };
  const editFrame = (
    op: Op,
    label: string,
    origin: string,
    mergeBase?: number | null,
    keptDraft = false,
  ): boolean => {
    if (
      !canEditFrame({
        readonly,
        origin,
        frameSource,
        frameCommit,
        summaryCommit: summary?.commit ?? null,
        frameFor,
        selected,
        frameError,
        frameMissing,
        mergeBase: mergeBase ?? null,
        keptDraft,
      })
    ) {
      toasts.push(
        'info',
        'The frame source changed',
        'The draft must be reviewed on the current frame.',
      );
      return false;
    }
    const base = mergeBase ?? frameCommit;
    const coedit: CoeditMergeTarget | null =
      selected && base != null ? { entity: selected, base } : null;
    return edit(op, label, undefined, frameContext, sel, coedit);
  };
  $effect(() => {
    const pin = previewPin;
    if (
      pin?.op === session.previewOp &&
      pin?.frameContext != null &&
      pin.frameContext !== frameContext
    )
      session.previewOpen = false;
  });

  /** The labels the editor knows with those the previewed edit adds, for its axioms. */
  const previewLabels = $derived.by(() => {
    const added = session.previewOp ? opAxioms(session.previewOp).add : [];
    const extra = labelsOf(added.filter((a): a is AxiomJson => typeof a !== 'string'));
    if (!extra.size) return labels;
    const m = new Map(labels);
    for (const [k, v] of extra) if (!m.has(k)) m.set(k, v);
    return m;
  });

  const describe = (a: AxiomInput) =>
    describeAxiom(
      a,
      (iri) => {
        if (!previewLabels.get(iri)?.length) batch.want(iri);
        return entityName(iri, previewLabels, prefixes, langs);
      },
      prefixes,
    );

  // --- create, rename, delete --------------------------------------------------------------
  let policy = $state<IriPolicy>(localPolicy('', null));
  $effect(() => {
    const iri = summary?.header.iri ?? null;
    untrack(() => (policy = localPolicy(name, iri)));
  });
  const taken = $derived(new Set([...entities.values()].flat()));

  let createOpen = $state(false);
  let reserved = $state('');
  let policyReady = $state(false);
  let createScope = $state('');
  $effect(() => {
    if (createScope !== JSON.stringify([target, graph]) || readonly) createOpen = false;
  });
  let createKind = $state<EntityKind>('Class');
  let createParent = $state<string | null>(null);
  let createLabel = $state('');
  let createLang = $state('en');
  let createIri = $state('');
  let createIriTouched = $state(false);
  let createProblem = $state<string | null>(null);
  $effect(() => {
    if (!createOpen || createIriTouched) return;
    createIri = mintIri(policy, createLabel, createKind, taken);
  });
  function openCreate(kind: EntityKind, parent: string | null) {
    createKind = kind;
    createParent = parent;
    createLabel = '';
    createLang = langs[0]?.split('-')[0] ?? 'en';
    createIriTouched = false;
    createProblem = null;
    createIri = mintIri(policy, '', kind, taken);
    createScope = JSON.stringify([target, graph]);
    reserved = '';
    policyReady = false;
    createOpen = true;
  }
  async function submitCreate() {
    if (!policyReady || !createOpen || readonly) return;
    const scope = createScope;
    const iri = reserved || createIri.trim();
    if (!validIri(iri)) return void (createProblem = 'The IRI is not an absolute IRI.');
    if (!validLang(createLang.trim()))
      return void (createProblem = 'The language tag is not valid.');
    if (taken.has(iri))
      return void (createProblem = 'The ontology already has an entity with this IRI.');
    try {
      const used = await api.query(target, usedQuery(iri, sel.graph), { nocache: true });
      if (used.boolean) return void (createProblem = 'The graph already uses this IRI.');
    } catch {
      /* the dry run still shows what the edit does */
    }
    if (!createOpen || scope !== createScope || readonly || iri !== (reserved || createIri.trim()))
      return;
    const add: AxiomInput[] = [declaration(createKind, iri)];
    if (createLabel.trim())
      add.push(
        annotationAssertion(
          RDFS_LABEL,
          iri,
          createLang.trim()
            ? { '@value': createLabel.trim(), '@language': createLang.trim() }
            : { '@value': createLabel.trim() },
        ),
      );
    const p = createParent ? underParent(createKind, iri, createParent) : null;
    if (p) add.push(p);
    createOpen = false;
    const what = `Create ${KIND_SINGULAR[createKind]} ${createLabel.trim() || iriName(iri, prefixes)}`;
    edit({ kind: 'axioms', add, remove: [] }, what, () =>
      nav({ tab: null, kind: createKind, iri, view: null }),
    );
  }

  let renameOpen = $state(false);
  let renameFrom = $state('');
  let renameTo = $state('');
  let renameProblem = $state<string | null>(null);
  function openRename(iri: string) {
    renameFrom = iri;
    renameTo = iri;
    renameProblem = null;
    renameOpen = true;
  }
  async function submitRename() {
    const res = await validateRenameIri(target, sel.graph, renameFrom, renameTo);
    if (!res.ok) return void (renameProblem = res.error);
    renameOpen = false;
    const from = renameFrom;
    const to = res.to;
    edit(
      {
        kind: 'update',
        sparql: renameUpdate(from, to, sel.graph),
      },
      `Rename ${iriName(from, prefixes)} to ${iriName(to, prefixes)}`,
      () => {
        if (selected === from) void nav({ iri: to });
      },
    );
  }

  function remove(iri: string) {
    const uses = frameFor === iri ? frameItems.length : null;
    edit(
      { kind: 'removeEntity', iri },
      `Delete ${nameOf(iri)}${uses != null ? ` and the ${fmtCount(uses, 'axiom')} that mention${uses === 1 ? 's' : ''} it` : ''}`,
      () => {
        if (selected === iri) void nav({ iri: null, view: null });
      },
    );
  }

  let policyOpen = $state(false);
  let policyDraft = $state<IriPolicy>(localPolicy('', null));
  function savePolicyDraft() {
    if (!validIri(policyDraft.namespace)) return;
    policy = { ...policyDraft };
    savePolicy(name, policy);
    policyOpen = false;
  }

  // --- real-time co-editing presence and live entity delta stream (item 629) ------------------
  class RoomPresence {
    editors = $state.raw<CoeditEditor[]>([]);
    status = $state<string | null>(null);
  }
  let coeditActiveSessionId = $state<string | null>(null);
  let coeditRetiringSessions = $state<ReadonlySet<string>>(new Set());
  const coeditSelfSessions = $derived.by(() => {
    const ids = new Set(coeditRetiringSessions);
    if (coeditActiveSessionId) ids.add(coeditActiveSessionId);
    return ids;
  });
  let coeditDrafting = false;
  let coeditRoom: CoeditRoomHandle | null = null;

  function onFrameDraftChange(drafting: boolean) {
    if (coeditDrafting === drafting) return;
    coeditDrafting = drafting;
    coeditRoom?.setDrafting(drafting);
  }

  $effect(() => {
    const canEdit = !readonly;
    untrack(() => coeditRoom?.setCanEdit(canEdit));
  });

  // The first heartbeat reads the CSRF token. Track the session explicitly so
  // refreshing the same caller cannot recreate the room and its retry schedule.
  const roomSession = $derived.by(() => {
    if (branch) return branchScope === readableBranch ? branchSession : null;
    return auth.can(name, 'read') ? callerSessionKey(auth.who) : null;
  });
  // Switch the displayed peers with the entity or caller, before the effect runs.
  // Late callbacks can only write to the instance their room captured.
  const room = $derived(
    name && selected && roomSession
      ? { target, entity: selected, graph, presence: new RoomPresence() }
      : null,
  );
  $effect(() => {
    const current = room;
    if (!current) {
      coeditActiveSessionId = null;
      coeditRoom = null;
      return;
    }
    const handle = untrack(() =>
      startCoeditRoom({
        target: current.target,
        entity: current.entity,
        graph: current.graph,
        canEdit: !readonly,
        drafting: coeditDrafting,
        getDisplayName: () => untrack(() => auth.who?.principal?.name ?? undefined),
        getFrameCommit: () =>
          untrack(() =>
            coeditBaseCommit({
              frameCommit,
              headCommit: summary?.commit ?? null,
              failed: summary ? !!frameError && !framePending : !!loadError && !loading,
            }),
          ),
        ownCommits: session.own,
        onEditors: (editors) => {
          current.presence.editors = editors;
        },
        onStatus: (status) => {
          current.presence.status = status;
        },
        onReload: () => {
          void loadAll();
          void loadFrame();
        },
      }),
    );
    coeditRoom = handle;
    coeditActiveSessionId = handle.sessionId;

    return () => {
      if (coeditRoom === handle) coeditRoom = null;
      if (coeditActiveSessionId === handle.sessionId) coeditActiveSessionId = null;
      const retiring = handle.sessionId;
      coeditRetiringSessions = new Set([...coeditRetiringSessions, retiring]);
      void handle.stop().finally(() => {
        if (!pageMounted || !coeditRetiringSessions.has(retiring)) return;
        const next = new Set(coeditRetiringSessions);
        next.delete(retiring);
        coeditRetiringSessions = next;
      });
    };
  });

  // The room keeps the head of a snapshot that arrives before the page's first read settles.
  // A read that fails settles too, and leaves `summary` as it was.
  $effect(() => {
    void summary?.commit;
    void loadError;
    void loading;
    untrack(() => coeditRoom?.reconcileHead());
  });

  // --- live refresh ---------------------------------------------------------------------------
  /** Bumped to follow the change feed again after it stopped. */
  let followRun = $state(0);
  $effect(() => {
    const t = target;
    void followRun;
    if (!name) return;
    return session.follow(
      t,
      () => shown,
      () => loadedTarget === t,
    );
  });

  onMount(() => session.keys(() => access.restricted || readonly));
  onMount(() => () => individualLevel.drop());

  // the command palette (ROADMAP item 631): `/` filters the tree, and this page's commands
  let filterInput: HTMLInputElement | undefined = $state();
  let assertedTreeRef: ReturnType<typeof OntoTree> | undefined = $state();
  usePageSearch(() => {
    if (!filterInput) return false;
    filterInput.focus();
    filterInput.select();
  });
  async function copySelectedIri() {
    if (!selected) return;
    try {
      await navigator.clipboard.writeText(selected);
      toasts.push('success', 'Copied IRI', undefined, 1400);
    } catch (e) {
      toasts.error('Could not copy IRI', e);
    }
  }
  function onFilterKeyDown(e: KeyboardEvent) {
    if (e.key === 'Escape' && filter) {
      e.preventDefault();
      filter = '';
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      assertedTreeRef?.focus();
    }
  }
  /** The parent a new entity of `kind` gets from the selection, as the tree's button does. */
  const createParentFor = (kind: EntityKind) =>
    selected &&
    frameFor === selected &&
    frameKinds.includes(kind === 'NamedIndividual' ? 'Class' : kind)
      ? selected
      : null;
  useCommands(() => [
    {
      id: 'workbench.page',
      label: 'Open page in Browse',
      icon: 'book',
      keywords: ['browse', 'page', 'read', 'open page'],
      active: () => !!name && !!selected,
      run: () => void goto(routes.browse(name, { iri: selected, graph, branch })),
    },
    {
      id: 'ontology.copyIri',
      label: 'Copy selected entity IRI',
      icon: 'copy',
      keywords: ['iri', 'uri', 'clipboard', 'copy'],
      active: () => !!selected,
      run: () => void copySelectedIri(),
    },
    {
      id: 'ontology.inferred',
      label: 'Toggle inferred hierarchy',
      icon: 'layers',
      keywords: ['inferred', 'reasoner', 'classification', 'entailment', 'show', 'hide'],
      active: () => !!name && !!inferredKind,
      run: () => void nav({ inferred: inferredOn ? null : '1' }),
    },
    {
      id: 'ontology.session',
      label: 'Start session',
      icon: 'branch',
      keywords: ['edit', 'branch'],
      subtitle: 'Edit on a branch of your own, then merge it',
      writes: true,
      active: () => !!name && canWrite && !branch,
      run: startSession,
    },
    ...TREE_KINDS.map((k) => ({
      id: `ontology.kind.${k}`,
      label: `Show ${KIND_LABEL[k].toLowerCase()} tree`,
      icon: 'tree',
      keywords: ['tree', 'hierarchy', KIND_LABEL[k].toLowerCase()],
      active: () => !!name && (tab !== 'tree' || kind !== k),
      run: () => void nav({ tab: null, kind: k === 'Class' ? null : k, iri: null, view: null }),
    })),
    ...(
      [
        ['frame', 'Frame', ['axioms', 'properties']],
        ['usage', 'Usage', ['references', 'mentions']],
        ['history', 'History', ['commits', 'revisions']],
        ['discussion', 'Discussion', ['comments', 'threads']],
      ] as const
    ).map(([v, title, kw]) => ({
      id: `ontology.view.${v}`,
      label: `Entity view: ${title}`,
      icon: 'book',
      keywords: ['entity', 'view', ...kw],
      active: () => !!name && !!selected && view !== v,
      run: () => void nav({ view: v === 'frame' ? null : v }),
    })),
    ...TREE_KINDS.map((k) => ({
      id: `ontology.new.${k}`,
      label: `New ${KIND_SINGULAR[k]}…`,
      icon: 'plus',
      keywords: ['create', 'add', 'entity'],
      active: () => !!name && !readonly,
      run: () => openCreate(k, createParentFor(k)),
    })),
    {
      id: 'ontology.undo',
      label: 'Undo',
      icon: 'stepBack',
      active: () => !readonly && !access.restricted && session.done.length > 0,
      run: () => void session.undoLast(),
    },
    {
      id: 'ontology.redo',
      label: 'Redo',
      icon: 'stepForward',
      active: () => !readonly && !access.restricted && session.undone.length > 0,
      run: () => void session.redoLast(),
    },
    {
      id: 'ontology.dlquery',
      label: 'Open DL query',
      icon: 'query',
      keywords: ['description logic', 'manchester'],
      active: () => !!name && tab !== 'dlquery',
      run: () => void nav({ tab: 'dlquery' }),
    },
    {
      id: 'ontology.shapes',
      label: 'Open SHACL shapes editor',
      icon: 'check',
      keywords: ['shacl', 'shapes', 'validate', 'workbench'],
      active: () => !!name,
      run: () => void goto(routes.shapes(name, { branch })),
    },
    {
      id: 'ontology.changeRequests',
      label: 'Open Change requests',
      icon: 'merge',
      keywords: ['governance', 'review', 'change request', 'vocabulary'],
      active: () => !!name,
      run: () => void goto(routes.changeRequests(name)),
    },
  ]);
  useProvider(
    branchProvider({
      list: () => branchList.map((b) => b.name),
      current: () => branch ?? MAIN,
      choose: (n) => void nav({ branch: n === MAIN ? null : n }),
    }),
  );

  const counts = $derived(
    Object.fromEntries(
      TREE_KINDS.map((k) => [k, summary?.entities[k] ?? entities.get(k)?.length ?? 0]),
    ),
  );
  const headerTitle = $derived(
    summary?.header.iri ? nameOf(summary.header.iri) : 'Anonymous ontology',
  );
  // the ontology's own label is the one name the head asks for, once the summary is in
  $effect(() => {
    const iri = summary?.header.iri;
    if (iri) batch.want(iri);
  });
</script>

<svelte:head><title>Ontology{name ? ` · ${name}` : ''} | Sparkles</title></svelte:head>

<div class="page page-container workbench fill onto">
  <header class="page-head">
    <div class="title">
      <h1>Ontology</h1>
      <p class="meta">
        {#if summary}
          {headerTitle} · commit {summary.commit}
          {#if summary.header.versionIri}· version {iriName(
              summary.header.versionIri,
              prefixes,
            )}{/if}
        {:else if !name}
          Choose a dataset in the top bar.
        {:else}
          <span class="spinner"></span> Reading the ontology of {name}…
        {/if}
      </p>
    </div>
    <div class="tw:hidden tw:md:flex tw:items-center">
      <WorkbenchSessionActions
        {name}
        {branch}
        {currentBranch}
        {canWrite}
        readonly={readonly || access.restricted}
        {session}
        onretryFollow={() => followRun++}
        onstartSession={startSession}
      />
    </div>
    {#if name}
      <div class="tw:flex tw:items-center tw:md:hidden">
        <Sheet.Root bind:open={mobileSheetOpen}>
          <Sheet.Trigger>
            {#snippet child({ props })}
              <Button
                {...props}
                variant="secondary"
                size="sm"
                data-testid="onto-mobile-sheet-trigger"
              >
                <Icon name="sliders" size={14} />
                Author &amp; tools
              </Button>
            {/snippet}
          </Sheet.Trigger>
          <Sheet.Content side="bottom" data-testid="onto-mobile-sheet">
            <Sheet.Header>
              <Sheet.Title>Authoring &amp; tools</Sheet.Title>
              <Sheet.Description>
                {headerTitle}{branch ? ` · ${branch}` : ''}
              </Sheet.Description>
            </Sheet.Header>
            <div class="tw:flex tw:flex-col tw:gap-sp-3 tw:overflow-y-auto tw:px-sp-4 tw:py-sp-3">
              <div class="tw:flex tw:flex-wrap tw:items-center tw:gap-sp-2">
                {#if !readonly && kindTab}
                  <Button
                    variant="default"
                    size="sm"
                    onclick={() => {
                      mobileSheetOpen = false;
                      openCreate(kindTab, createParentFor(kindTab));
                    }}
                  >
                    <Icon name="plus" size={13} />
                    New {KIND_SINGULAR[kindTab]}
                  </Button>
                {/if}
                <Button
                  variant="secondary"
                  size="sm"
                  onclick={() => {
                    mobileSheetOpen = false;
                    policyDraft = { ...policy };
                    policyOpen = true;
                  }}
                >
                  <Icon name="key" size={13} />
                  IRI policy
                </Button>
                <WorkbenchSessionActions
                  {name}
                  {branch}
                  {currentBranch}
                  {canWrite}
                  readonly={readonly || access.restricted}
                  {session}
                  onretryFollow={() => followRun++}
                  onstartSession={() => {
                    mobileSheetOpen = false;
                    void startSession();
                  }}
                  onundo={() => void mobileUndoRedo(false)}
                  onredo={() => void mobileUndoRedo(true)}
                />
              </div>
              <WorkbenchContextBar
                {graph}
                {graphs}
                {branch}
                branches={branchList}
                {prefixes}
                ongraph={(g) => nav({ graph: g, iri: null })}
                onbranch={(b) => nav({ branch: b })}
              >
                {#snippet afterGraph()}
                  <label
                    class="form-row check"
                    title="Include or exclude the axioms of the imported graphs"
                  >
                    <input
                      type="checkbox"
                      checked={withImports}
                      onchange={(e) => nav({ imports: e.currentTarget.checked ? null : '0' })}
                    />
                    Imported axioms
                  </label>
                  <label class="form-row check"
                    ><input
                      type="checkbox"
                      checked={searchInferences}
                      onchange={(e) => nav({ inferences: e.currentTarget.checked ? 'true' : null })}
                    />Search inferences</label
                  >
                  {#if searchStatus}<small role="status">{searchStatus}</small>{/if}
                  {#if searchAt}<small
                      >Searching {searchAt}. Editor frames show the branch head.</small
                    >{/if}
                {/snippet}
              </WorkbenchContextBar>
              <div
                class="tw:flex tw:flex-col tw:gap-sp-1-5 tw:border-t tw:border-border tw:pt-sp-2-5"
              >
                <span class="tw:text-xs tw:font-semibold tw:text-muted-foreground">Tools</span>
                <div class="tw:flex tw:flex-wrap tw:gap-sp-1-5">
                  {#each ALL_TOOL_TABS as [t, l] (t)}
                    <Button
                      variant={tab === t ? 'secondary' : 'ghost'}
                      size="sm"
                      onclick={() => {
                        mobileSheetOpen = false;
                        void nav({ tab: t });
                      }}
                    >
                      {l}
                    </Button>
                  {/each}
                </div>
              </div>
            </div>
          </Sheet.Content>
        </Sheet.Root>
      </div>
    {/if}
  </header>
  {#if name}
    <WorkbenchSideErrors
      graphsError={side.graphsError}
      branchesError={side.branchesError}
      {branch}
      onretry={() => void loadSide()}
    />
    <div class="tw:hidden tw:md:block">
      <WorkbenchContextBar
        {graph}
        {graphs}
        {branch}
        branches={branchList}
        {prefixes}
        ongraph={(g) => nav({ graph: g, iri: null })}
        onbranch={(b) => nav({ branch: b })}
      >
        {#snippet afterGraph()}
          <label
            class="form-row check"
            title="Include or exclude the axioms of the imported graphs"
          >
            <input
              type="checkbox"
              checked={withImports}
              onchange={(e) => nav({ imports: e.currentTarget.checked ? null : '0' })}
            />
            Imported axioms
          </label>
          <label class="form-row check"
            ><input
              type="checkbox"
              checked={searchInferences}
              onchange={(e) => nav({ inferences: e.currentTarget.checked ? 'true' : null })}
            />Search inferences</label
          >
          {#if searchStatus}<small role="status">{searchStatus}</small>{/if}
          {#if searchAt}<small>Searching {searchAt}. Editor frames show the branch head.</small
            >{/if}
        {/snippet}
      </WorkbenchContextBar>
    </div>
  {/if}

  <WorkbenchStatusBanners
    {name}
    {branch}
    {canWrite}
    {protectedBranch}
    {sessionError}
    sessionNotice={session.notice}
    ondismissNotice={() => (session.notice = null)}
    readonlyViews="The tree, DL Query, the header and the history still read."
    loadError={loadError ? api.errorMessage(loadError) : null}
    loadErrorTitle="The ontology could not be read."
  />
  {#if name && (summary || (tab === 'tree' && !loadError))}
    <div
      class="onto-tabs tw:flex tw:min-w-0 tw:items-center tw:justify-between tw:gap-sp-2 tw:border-b tw:border-border"
    >
      <Tabs.Root
        value={primaryTabValue}
        onValueChange={(v) => {
          if (v) void nav({ tab: v === 'tree' ? null : v });
        }}
        class="tw:min-w-0 tw:flex-1 tw:gap-0"
      >
        <Tabs.List
          variant="underline"
          aria-label="Ontology views"
          class="tw:w-full tw:border-b-0"
          data-testid="onto-primary-tabs"
        >
          {#each PRIMARY_TABS as [t, l] (t)}
            <Tabs.Trigger value={t}>{l}</Tabs.Trigger>
          {/each}
        </Tabs.List>
      </Tabs.Root>

      <DropdownMenu.Root>
        <DropdownMenu.Trigger>
          {#snippet child({ props })}
            <Button
              {...props}
              variant={activeToolLabel ? 'secondary' : 'ghost'}
              size="sm"
              class="tw:shrink-0"
              data-testid="onto-tools-trigger"
            >
              <Icon name="sliders" size={13} />
              {activeToolLabel ? `Tools · ${activeToolLabel}` : 'Tools'}
              <Icon name="chevronDown" size={12} />
            </Button>
          {/snippet}
        </DropdownMenu.Trigger>
        <DropdownMenu.Content align="end" data-testid="onto-tools-menu">
          {#each TOOL_TABS as [t, l] (t)}
            <DropdownMenu.Item onSelect={() => void nav({ tab: t })}>
              {l}
            </DropdownMenu.Item>
          {/each}
          <DropdownMenu.Separator />
          {#each EXTRA_TOOL_TABS as [t, l] (t)}
            <DropdownMenu.Item onSelect={() => void nav({ tab: t })}>
              {l}
            </DropdownMenu.Item>
          {/each}
        </DropdownMenu.Content>
      </DropdownMenu.Root>
    </div>
    {#if tab === 'review' && summary}
      {#key JSON.stringify([scopeKey(), selected])}
        <Review
          {target}
          {sel}
          {selected}
          {etag}
          commit={summary.commit}
          readonly={readonly || summaryStale || loading}
          restricted={access.restricted}
          name={(i) => iriName(i, prefixes)}
          add={(add) =>
            edit(
              { kind: 'axioms', add, remove: [] },
              'Add Manchester document axioms',
              undefined,
              null,
              { graph, imports: false },
            )}
          refresh={() => void loadAll()}
          committed={(seq, label, iri) => {
            session.record(seq, label);
            discussed(seq);
            if (iri) void nav({ iri });
            toasts.push('success', label, seq == null ? 'No changes.' : 'Commit ' + seq);
          }}
        />
      {/key}
    {:else if tab === 'axioms' && summary}
      <section class="panel" aria-label="Ontology axioms and header">
        <div class="panel-head"><h2>Ontology axioms &amp; header</h2></div>
        <div class="panel-body">
          <OntoHeader
            {target}
            {sel}
            {summary}
            full={fullShown}
            {fullLoading}
            fullError={fullFailed}
            onfull={loadFull}
            name={nameOf}
            {prefixes}
            {annotationProperties}
            {readonly}
            onedit={(op, label) => edit(op, label)}
            onrename={openRename}
          />
        </div>
      </section>
    {:else if tab === 'bulk' && summary}
      <section class="panel" aria-label="Bulk edits">
        <div class="panel-body">
          {#key `${target}|${graph}`}<BulkEdit
              {target}
              {graph}
              commit={summary.commit ?? null}
              {readonly}
              {prefixes}
              {annotationProperties}
              graphs={summary.graphs}
              name={nameOf}
              onedit={(op, label) =>
                // the plan was read without the imports, and its edit reads and writes the same
                edit(op, label, undefined, null, { graph, imports: false })}
            />{/key}
        </div>
      </section>
    {:else if tab === 'patterns' && summary}
      <section class="panel" aria-label="Pattern axiom generation">
        <div class="panel-body">
          {#key `${target}|${graph}`}<OntoPatterns
              {target}
              {sel}
              {etag}
              {readonly}
              oncommitted={discussed}
              commitCoordinator={patternCommit}
              externalApplying={patternPendingTargets.has(target)}
            />{/key}
        </div>
      </section>
    {:else if tab === 'imports' && summary}
      <section class="panel" aria-label="Imports">
        <div class="panel-body">
          {#key target}<OntoImports
              {target}
              root={graph ?? 'default'}
              closure={summary.closure ?? []}
              {etag}
              {readonly}
              imports={withImports}
              name={(i) => (i === 'default' ? 'default graph' : iriName(i, prefixes))}
              oncommitted={discussed}
              onchanged={() => importsRev++}
            />{/key}
        </div>
      </section>
    {:else if tab === 'discussions' && summary}
      <section class="panel" aria-label="Discussions">
        <div class="panel-body">
          {#key `${target}|${graph}`}<Discussions
              {target}
              {sel}
              {readonly}
              user={commenter}
              name={nameOf}
              refreshKey={summary.commit ?? 0}
              oncommitted={discussed}
              onopen={(iri) => nav({ tab: null, iri, view: 'discussion' })}
            />{/key}
        </div>
      </section>
    {:else if tab === 'history' && summary}
      <section class="panel" aria-label="History">
        <div class="panel-body">
          <EditorHistory
            {name}
            {target}
            {branch}
            {graph}
            {langs}
            {prefixes}
            onopen={(iri) => nav({ tab: null, iri, view: null })}
            refreshKey={summary?.commit ?? 0}
          />
        </div>
      </section>
    {:else}
      <div class="panes split-view">
        <section class="panel trees" aria-label="Entities">
          {#if kindTab}
            <div class="tree-bar">
              <select
                class="select sm kind-select"
                aria-label="Entity kind"
                value={kind}
                onchange={(e) =>
                  nav({
                    kind: e.currentTarget.value === 'Class' ? null : e.currentTarget.value,
                    iri: null,
                    view: null,
                  })}
              >
                {#each TREE_KINDS as k (k)}<option value={k}
                    >{KIND_LABEL[k]}{counts[k]
                      ? ` · ${fmtInt(counts[k])}`
                      : !summary
                        ? ' · …'
                        : ''}</option
                  >{/each}
              </select>
              <input
                class="input"
                type="search"
                placeholder="Filter {KIND_LABEL[kindTab].toLowerCase()}"
                aria-label="Filter"
                bind:this={filterInput}
                bind:value={filter}
                onkeydown={onFilterKeyDown}
              />
              {#if !readonly}
                <button
                  class="btn sm"
                  onclick={() => openCreate(kindTab, createParentFor(kindTab))}
                  title={selected
                    ? `New ${KIND_SINGULAR[kindTab]} under the selection`
                    : `New ${KIND_SINGULAR[kindTab]}`}><Icon name="plus" size={13} /> New</button
                >
              {/if}
              {#if inferredKind}
                <div class="segmented sm hierarchy-mode" role="group" aria-label="Hierarchy mode">
                  <button
                    type="button"
                    aria-pressed={hierarchyMode === 'asserted'}
                    onclick={() => setHierarchyMode('asserted')}
                    title="Show asserted ontology hierarchy">Asserted</button
                  >
                  <button
                    type="button"
                    aria-pressed={hierarchyMode === 'inferred'}
                    onclick={() => setHierarchyMode('inferred')}
                    title="Show kept and inferred hierarchy beside asserted">Inferred</button
                  >
                  {#if kindTab === 'Class'}
                    <button
                      type="button"
                      aria-pressed={hierarchyMode === 'diff'}
                      onclick={() => setHierarchyMode('diff')}
                      title="Overlay inferred superclasses, equivalences, disjoints, and unsatisfiable classes over the asserted hierarchy"
                      >Diff</button
                    >
                  {/if}
                </div>
              {/if}
              <button
                class="btn ghost icon sm"
                aria-label="IRI policy"
                title="How new entities get their IRIs"
                onclick={() => ((policyDraft = { ...policy }), (policyOpen = true))}
                ><Icon name="key" size={13} /></button
              >
            </div>
            {#if kindTab === 'Class' && hierarchyMode === 'diff'}
              <div class="diff-pane">
                <div class="diff-head">
                  <h2 class="col-title">
                    Asserted vs. Inferred Diff
                    {#if classification}
                      <span class="faint">{classificationNote(classification)}</span>
                    {/if}
                  </h2>
                </div>
                {@render comparisonControls()}
                {#if inferredConsistency}<p class="small pad-x">
                    {inferredConsistency.label} · {inferredConsistency.detail}
                  </p>{/if}
                {#if classifyError}
                  <p class="error-box pad-x" role="alert">{classifyError}</p>
                {/if}
                {#if classification}
                  <div class="pad-x">
                    <ReasoningTelemetry {classification} compact />
                  </div>
                {/if}
                {#if mergedDiff && mergedDiff.unsatReport.total > 0 && summary}
                  <div class="pad-x">
                    <UnsatDebugger
                      report={mergedDiff.unsatReport}
                      {prefixes}
                      nameOf={inferredIriName}
                      compact
                      onopen={(iri) => nav({ iri })}
                      onjustify={comparisonWhy
                        ? (i, _role, opener) => {
                            if (comparisonWhy) whyTarget = comparisonWhy(opener, i);
                          }
                        : undefined}
                    />
                  </div>
                {/if}
                {#if mergedDiff}
                  <div
                    class="diff-summary pad-x"
                    role="status"
                    data-testid="hierarchy-diff-summary"
                  >
                    <span class="badge warn"
                      >+{fmtInt(mergedDiff.stats.newInferredEdges)} inferred</span
                    >
                    {#if mergedDiff.stats.uncomparedInferredEdges > 0}
                      <span
                        class="badge"
                        title="Inferred edges under unloaded asserted subtrees are not flagged as +inferred until those subtrees are expanded"
                      >
                        {fmtInt(mergedDiff.stats.uncomparedInferredEdges)} uncompared
                      </span>
                    {/if}
                    {#if mergedDiff.stats.equivalentGroups > 0}
                      <span class="badge">≡ {fmtInt(mergedDiff.stats.equivalentGroups)} equiv</span>
                    {/if}
                    {#if mergedDiff.stats.unsatisfiableTotal > 0}
                      <span class="badge danger">
                        {#if mergedDiff.unsatReport.clustered === false}
                          {fmtInt(mergedDiff.stats.unsatisfiableTotal)} unsat
                        {:else}
                          {fmtInt(mergedDiff.stats.unsatisfiableTotal)} unsat ({fmtInt(
                            mergedDiff.stats.rootUnsatisfiable,
                          )} root)
                        {/if}
                      </span>
                    {/if}
                  </div>
                  <div class="tree-scroll">
                    <OntoTree
                      label="Classes (asserted vs inferred diff)"
                      roots={mergedDiff.roots}
                      children={(id) => mergedDiff?.children.get(id) ?? []}
                      name={diffName}
                      onview={(ids) => {
                        if (iriForm.mode === 'label') for (const id of ids) explicit.wantLabel(id);
                      }}
                      sub={subOf}
                      keep={diffKeep}
                      badge={(id, parent) => diffBadge(id, parent).text}
                      badgeTone={(id, parent) => diffBadge(id, parent).tone}
                      open={openSet('diff')}
                      {selected}
                      onselect={(id) => nav({ iri: id })}
                      ontoggle={(id) => toggle('diff', id)}
                    />
                  </div>
                {:else if classifying}
                  <p class="empty">
                    <span class="spinner"></span> Classifying ontology for diff view…
                  </p>
                {:else}
                  <p class="empty">
                    Run <strong>Classify tree</strong> to compare asserted and inferred class hierarchies.
                  </p>
                {/if}
              </div>
            {:else}
              <div class="tree-cols" class:dual={!!inferredKind && inferredOn}>
                <div class="tree-col">
                  {#if inferredKind && inferredOn}<h2 class="col-title">Asserted</h2>{/if}
                  <div class="tree-scroll">
                    {#if (level || kindTab === 'NamedIndividual') && filtered}
                      {#if filtered.pending}
                        <p class="empty">Searching…</p>
                      {:else}
                        {#if filtered.error}<p class="error-box" role="alert">
                            {filtered.error}
                          </p>{/if}
                        {#if filtered.absent}<p class="faint small">
                            Some search matches are absent at the displayed revision.
                          </p>{/if}
                        {#if filtered.tree.roots.length}
                          <OntoTree
                            bind:this={assertedTreeRef}
                            label="{KIND_LABEL[kindTab]} ({filtered.inferred
                              ? 'including inferences'
                              : 'asserted'})"
                            roots={filtered.tree.roots}
                            children={(id) => filtered?.tree.children.get(id) ?? []}
                            name={filtered.resultLabels
                              ? (id) =>
                                  id === '@untyped'
                                    ? 'Untyped'
                                    : entityName(
                                        groupIri(id) ?? id,
                                        filtered!.resultLabels!,
                                        prefixes,
                                        langs,
                                      )
                              : kindTab === 'NamedIndividual'
                                ? individualName
                                : treeName}
                            sub={kindTab === 'NamedIndividual' ? individualSub : subOf}
                            open={filtered.tree.nodes}
                            {selected}
                            keep={filtered.tree.nodes}
                            onselect={(id) =>
                              searchAt && !isGroup(id)
                                ? goto(
                                    routes.browse(name, { iri: id, graph, branch, at: searchAt }),
                                  )
                                : kindTab === 'NamedIndividual'
                                  ? individualSelect(id)
                                  : nav({ iri: id })}
                            ontoggle={() => {}}
                          />
                        {:else if !filtered.error}
                          <p class="empty">
                            {kindTab === 'NamedIndividual'
                              ? 'No matching individuals at this revision.'
                              : `Nothing matches “${filtered.text}”.`}
                          </p>
                        {/if}
                      {/if}
                    {:else if level}
                      {#if rowsOf().length}
                        <OntoTree
                          bind:this={assertedTreeRef}
                          label="{KIND_LABEL[kindTab]} (asserted)"
                          roots={rowsOf()}
                          children={(id) => rowsOf(id)}
                          more={(id) => level?.more(id) ?? false}
                          clipped={(p) => level?.clippedOf(p) ?? null}
                          failed={(p) => level?.failed(p) ?? null}
                          onmore={(p) => level?.next(p)}
                          name={treeName}
                          sub={subOf}
                          open={openSet(kindTab)}
                          {selected}
                          onselect={(id) => nav({ iri: id })}
                          ontoggle={(id) => toggleLevel(kindTab!, id)}
                        />
                      {:else if level.loading}
                        <p class="empty">Reading the {KIND_LABEL[kindTab].toLowerCase()}…</p>
                      {:else if level.error}
                        <p class="empty">{level.error}</p>
                      {:else}
                        <p class="empty">No {KIND_LABEL[kindTab].toLowerCase()}.</p>
                      {/if}
                    {:else if kindTab === 'NamedIndividual'}
                      {#if individualLevel.error}<p class="error-box" role="alert">
                          {individualLevel.error}
                        </p>{/if}
                      {#if individualLevel.roots().length}
                        <OntoTree
                          bind:this={assertedTreeRef}
                          label="Individuals (asserted)"
                          roots={individualLevel.roots()}
                          children={(id) => individualLevel.children(id)}
                          more={(id) => individualLevel.more(id)}
                          clipped={(p) => individualLevel.clippedOf(p)}
                          onmore={(p) => individualLevel.loadMore(p)}
                          name={individualName}
                          sub={individualSub}
                          count={(id) => (isGroup(id) ? individualLevel.counts[id] : 0)}
                          badge={(id) =>
                            isGroup(id)
                              ? null
                              : (individualLevel.types[id] ?? []).map(nameOf).join(', ') || null}
                          open={openSet(kindTab)}
                          {selected}
                          onselect={individualSelect}
                          ontoggle={(id) => individualSelect(id)}
                        />
                      {:else if individualLevel.loading || !summary}
                        <p class="empty">Reading the individuals…</p>
                      {:else}
                        <p class="empty">No individuals.</p>
                      {/if}
                    {/if}
                  </div>
                </div>
                {#if inferredKind && inferredOn}
                  <div class="tree-col">
                    <div class="tree-scroll">
                      {#key importsRev}
                        <InferredTreeView
                          {target}
                          {graph}
                          imports={sel.imports}
                          commit={summary?.commit ?? null}
                          kind={inferredKind}
                          {selected}
                          pins={inferredPins}
                          onopen={(iri) => nav({ iri })}
                        />
                      {/key}
                    </div>
                    {#if kindTab === 'Class'}
                      <h2 class="col-title">
                        Inferred
                        {#if classification}<span class="faint"
                            >{classificationNote(classification)}</span
                          >{/if}
                      </h2>
                      {@render comparisonControls()}
                      {#if classification?.nodesTruncated}<p class="note pad-x">
                          {classification.partial
                            ? 'This partial classification is not retained across pages, so only its first page of taxonomy nodes is shown.'
                            : "The browser's taxonomy display limit was reached."}
                        </p>{/if}
                      <div class="tree-scroll">
                        {#if classifying}<p class="faint">
                            <span class="spinner"></span> Classifying…
                          </p>{/if}
                        {#if classifyError}<p class="error-box" role="alert">
                            {classifyError}
                          </p>{/if}
                        {#if inferred && classification}
                          <ReasoningTelemetry {classification} compact />
                          {#if mergedDiff && mergedDiff.unsatReport.total > 0 && summary}
                            <UnsatDebugger
                              report={mergedDiff.unsatReport}
                              {prefixes}
                              nameOf={inferredIriName}
                              compact
                              onopen={(iri) => nav({ iri })}
                              onjustify={comparisonWhy
                                ? (i, _role, opener) => {
                                    if (comparisonWhy) whyTarget = comparisonWhy(opener, i);
                                  }
                                : undefined}
                            />
                          {/if}
                          <div class="classify-status" role="status">
                            {#if classification.tier}
                              <span class="badge">{classification.tier.toUpperCase()}</span>
                            {/if}
                            {#if classification.partial}
                              <span class="badge warn"
                                >Partial · {fmtCount(
                                  classification.incompleteCount ?? inferredIncomplete.size,
                                  'open class',
                                  'open classes',
                                )}</span
                              >
                            {/if}
                            {#if inferredConsistency}
                              <span
                                class="badge"
                                class:ok={inferredConsistency.tone === 'ok'}
                                class:warn={inferredConsistency.tone === 'warn'}
                                class:danger={inferredConsistency.tone === 'danger'}
                                >{inferredConsistency.label}</span
                              >
                            {/if}
                          </div>
                          {#if classification.partial}
                            <p class="warn-box" role="status">
                              Partial hierarchy ({classification.tier?.toUpperCase() ??
                                'classification'}). Proved subsumptions are shown;
                              {fmtCount(
                                classification.incompleteCount ?? inferredIncomplete.size,
                                'class',
                                'classes',
                              )} marked open may miss inferred superclasses or equivalences.
                              {#if (classification.incompleteCount ?? 0) > (classification.incomplete?.length ?? 0)}
                                Showing markers for the first {fmtInt(
                                  classification.incomplete?.length ?? 0,
                                )} of {fmtInt(classification.incompleteCount ?? 0)} open classes.
                              {/if}
                            </p>
                          {:else if (classification.incompleteCount ?? 0) > (classification.incomplete?.length ?? 0)}
                            <p class="warn-box" role="status">
                              Showing open-class markers for the first {fmtInt(
                                classification.incomplete?.length ?? 0,
                              )} of {fmtInt(classification.incompleteCount ?? 0)} incomplete classes.
                            </p>
                          {/if}
                          {#if inferredConsistency?.state === 'inconsistent'}
                            <p class="error-box" role="alert">
                              {inferredConsistency.detail}
                            </p>
                          {:else if inferredConsistency?.state === 'unknown'}
                            <p class="warn-box" role="status">
                              {inferredConsistency.detail}
                            </p>
                          {/if}
                          <OntoTree
                            label="Classes (inferred)"
                            roots={inferred.tree.roots}
                            children={(id) => inferred?.tree.children.get(id) ?? []}
                            name={inferredName}
                            onview={(ids) => {
                              for (const id of ids)
                                for (const c of inferred?.classesOf.get(id) ?? [])
                                  explicit.wantLabel(c);
                            }}
                            badge={(id) =>
                              inferredNodeStatus(id, inferred.classesOf, inferredIncomplete).badge}
                            badgeTone={(id) =>
                              inferredNodeStatus(id, inferred.classesOf, inferredIncomplete).tone}
                            open={openSet('inferred')}
                            selected={selected ? (inferred.nodeOf.get(selected) ?? null) : null}
                            keep={inferredKeep}
                            onselect={(id) => {
                              const c = inferred?.classesOf.get(id)?.[0];
                              if (c) void nav({ iri: c });
                            }}
                            ontoggle={(id) => toggle('inferred', id)}
                          />
                        {/if}
                      </div>
                    {/if}
                  </div>
                {/if}
              </div>
            {/if}
          {/if}
          {#if tab === 'dlquery'}
            {@render dlPanel()}
          {/if}
        </section>

        <section class="panel detail" aria-label="Details">
          {#if kindTab && selected}
            <TreeCrumbs
              roots={kindTab === 'NamedIndividual' ? individualLevel.roots() : rowsOf()}
              children={(id) =>
                kindTab === 'NamedIndividual' ? individualLevel.children(id) : rowsOf(id)}
              target={selected}
              name={kindTab === 'NamedIndividual' ? individualName : nameOf}
              onselect={(id) =>
                kindTab === 'NamedIndividual' ? individualSelect(id) : nav({ iri: id })}
            />
          {/if}
          {#if !selected}
            <div class="panel-head"><h2>Ontology header</h2></div>
            <div class="panel-body">
              {#if summary}
                <OntoHeader
                  {target}
                  {sel}
                  {summary}
                  full={fullShown}
                  {fullLoading}
                  fullError={fullFailed}
                  onfull={loadFull}
                  name={nameOf}
                  {prefixes}
                  {annotationProperties}
                  {readonly}
                  onedit={(op, label) => edit(op, label)}
                  onrename={openRename}
                />
              {:else}
                <p class="faint"><span class="spinner"></span> Reading the ontology…</p>
              {/if}
            </div>
          {:else}
            <OntoFrameHeader
              iri={selected}
              label={nameOf(selected)}
              {prefixes}
              kinds={frameKinds}
              readonly={readonly || !frameKinds.length}
              browseHref={routes.browse(name, { iri: selected, graph, branch })}
              coeditStatus={room?.presence.status ?? null}
              onrename={openRename}
              ondelete={remove}
              oncopy={() => void copySelectedIri()}
            >
              {#snippet presence()}
                {#if room}
                  <PresenceBadges
                    editors={room.presence.editors}
                    selfSessionId={coeditSelfSessions}
                  />
                {/if}
              {/snippet}
              {#snippet extraActions()}
                <WatchButton dataset={name} branch={branch ?? MAIN} {graph} entity={selected!} />
              {/snippet}
            </OntoFrameHeader>
            <div class="view-bar">
              <div class="segmented" role="group" aria-label="Entity views">
                <button aria-pressed={view === 'frame'} onclick={() => nav({ view: null })}
                  >Frame</button
                >
                <button aria-pressed={view === 'usage'} onclick={() => nav({ view: 'usage' })}
                  >Usage{frameFor === selected && frameItems.length
                    ? ` ${fmtInt(frameItems.length)}`
                    : ''}</button
                >
                <button aria-pressed={view === 'history'} onclick={() => nav({ view: 'history' })}
                  >History</button
                >
                <button
                  aria-pressed={view === 'discussion'}
                  onclick={() => nav({ view: 'discussion' })}>Discussion</button
                >
              </div>
            </div>
            <div class="panel-body">
              {#if frameError}<p class="error-box" role="alert">{frameError}</p>{/if}
              {#if inferredOn && frameKind === 'Class' && inferred && selected}
                {@const sup = inferredParents(selected)}
                {#if inferredIncomplete.has(selected)}
                  <p class="inferred-sup warn-box" role="status">
                    <span class="badge warn">Open</span>
                    {#if classification?.partial}
                      This class was left open in the partial classification and may miss inferred
                      superclasses.
                    {:else if (classification?.excludedCount ?? 0) > 0 || (classification?.stats?.unmapped ?? 0) > 0}
                      This class is incomplete because the classification excluded or could not map
                      part of the input, and may miss inferred superclasses.
                    {:else}
                      This class is incomplete and may miss inferred superclasses.
                    {/if}
                  </p>
                {/if}
                {#if sup.length}
                  <p class="inferred-sup">
                    <span class="faint">Inferred direct superclasses:</span>
                    {#each sup as c, i (c)}{#if i},
                      {/if}<button class="link" onclick={() => nav({ iri: c })}
                        >{inferredIriName(c)}</button
                      >{#if comparisonWhy}<button
                          type="button"
                          class="btn xs ghost why-inline"
                          onclick={(e) => {
                            if (comparisonWhy && selected)
                              whyTarget = comparisonWhy(e.currentTarget, selected, 'parents', c);
                          }}>Why?</button
                        >{/if}{/each}
                  </p>
                {/if}
              {/if}
              {#if frameFor === selected && view === 'frame'}
                {#key frameMountKey(target, graph, selected)}
                  {#if frameCommit !== summary?.commit}<p class="faint">
                      Displaying frame commit {frameCommit}; reading commit {summary?.commit}.
                    </p>{/if}
                  <OntoFrame
                    kind={frameKind}
                    entityMissing={frameMissing}
                    iri={selected}
                    items={frameItems}
                    source={frameSource}
                    commit={frameCommit}
                    name={nameOf}
                    {prefixes}
                    {options}
                    {annotationProperties}
                    readonly={readonly || frameCommit !== summary?.commit}
                    {names}
                    search={searchNames}
                    {parse}
                    onedit={editFrame}
                    onopen={(iri) => nav({ iri, view: null })}
                    ondraftchange={onFrameDraftChange}
                  />
                  {#if frameKind === 'Class'}
                    {#key importsRev}
                      <ClassificationFrame
                        {target}
                        {graph}
                        imports={sel.imports}
                        iri={selected}
                        commit={frameCommit}
                        items={frameItems}
                        {prefixes}
                        pins={frameCommit === summary?.commit ? inferredPins : undefined}
                        classifyOptions={parsedDeadline.error ? undefined : classifyOptions}
                        onopen={(iri) => nav({ iri, view: null })}
                        onwhy={(t) => (whyTarget = t)}
                      />
                    {/key}
                  {:else if ['ObjectProperty', 'DataProperty', 'NamedIndividual'].includes(frameKind)}
                    {#key importsRev}
                      <MaterializedFrame
                        {target}
                        {graph}
                        imports={sel.imports}
                        kind={frameKind}
                        iri={selected}
                        commit={frameCommit}
                        items={frameItems}
                        {prefixes}
                        pins={frameCommit === summary?.commit ? inferredPins : undefined}
                        onopen={(iri) => nav({ iri, view: null })}
                      />
                    {/key}
                  {/if}
                {/key}
              {:else if view === 'discussion' && summary && selected}
                {#key `${target}|${graph}|${selected}`}<Discussions
                    {target}
                    {sel}
                    iri={selected}
                    {readonly}
                    user={commenter}
                    axioms={frameFor === selected ? frameItems.map((it) => it.ofn) : []}
                    name={nameOf}
                    refreshKey={summary.commit ?? 0}
                    oncommitted={discussed}
                  />{/key}
              {:else if view === 'history' && summary}
                {#key JSON.stringify([target, graph, selected, summary.commit])}
                  <AxiomHistory
                    {target}
                    {sel}
                    iri={selected}
                    commit={summary.commit}
                    readonly={readonly || access.restricted}
                    revert={(seq) =>
                      session.edit({ kind: 'revert', commit: seq }, 'Revert commit ' + seq)}
                  />
                {/key}
                <EntityHistory
                  {name}
                  {target}
                  {branch}
                  {sel}
                  iri={selected}
                  readonly={readonly || access.restricted}
                  refreshKey={summary.commit}
                  onrevert={(seq, label) => session.edit({ kind: 'revert', commit: seq }, label)}
                />
              {:else if frameFor === selected && view === 'usage'}
                {#if !usageGroups.length}<p class="empty">No axiom mentions this entity.</p>{/if}
                {#each usageGroups as [type, items] (type)}
                  <section class="usage" aria-label={type}>
                    <h3>{type} <span class="faint">{items.length}</span></h3>
                    <ul>
                      {#each items as it, i (it.ofn + i)}
                        <li>
                          <span class="mono small">{it.ofn}</span>
                          <span class="refs">
                            {#each mentionedBy(it).slice(0, 4) as m (m)}
                              <button class="link" onclick={() => nav({ iri: m, view: null })}
                                >{nameOf(m)}</button
                              >
                            {/each}
                          </span>
                        </li>
                      {/each}
                    </ul>
                  </section>
                {/each}
              {:else}
                <p class="faint"><span class="spinner"></span> Reading the entity…</p>
              {/if}
            </div>
          {/if}
        </section>
      </div>
    {/if}
  {:else if loading}
    <p class="faint"><span class="spinner"></span> Reading the ontology…</p>
  {:else if !name}
    <p class="empty">Choose a dataset to edit its ontology.</p>
  {/if}
</div>

<OntoPreview
  bind:open={session.previewOpen}
  title={session.previewTitle}
  {target}
  {sel}
  op={session.previewOp}
  {etag}
  head={summary?.commit ?? null}
  coedit={previewPin?.op === session.previewOp ? previewPin.coedit : null}
  pin={previewPin}
  {describe}
  oncommitted={(op, a) => void session.committed(op, a)}
  onstale={() => void session.stale()}
/>

<Modal bind:open={createOpen} title="New {KIND_SINGULAR[createKind]}" width={520}>
  <form
    id="create-form"
    class="dialog-form"
    onsubmit={(e) => {
      e.preventDefault();
      void submitCreate();
    }}
  >
    {#if createParent}
      <p class="muted">
        {createKind === 'NamedIndividual' ? 'An instance of' : 'Under'}
        <strong>{nameOf(createParent)}</strong>
        <button class="btn ghost sm" type="button" onclick={() => (createParent = null)}
          >At the top</button
        >
      </p>
    {/if}
    <div class="two">
      <label class="f grow">
        <span>Label</span>
        <!-- svelte-ignore a11y_autofocus -->
        <input class="input" bind:value={createLabel} autofocus required={!reserved} />
      </label>
      <label class="f">
        <span>Language</span>
        <input
          class="input"
          bind:value={createLang}
          size="6"
          aria-invalid={!validLang(createLang.trim())}
        />
      </label>
    </div>
    {#if createOpen}
      <Reservation
        {target}
        {graph}
        label={createLabel}
        bind:ready={policyReady}
        bind:reserved
        refresh={async () => {
          await loadAll();
          if (loadError || loading || !etag)
            throw new Error(
              loadError
                ? api.errorMessage(loadError)
                : 'The current graph revision could not be confirmed.',
            );
        }}
      />
    {/if}
    {#if policyReady && !reserved}
      <label class="f">
        <span
          >IRI <span class="faint"
            >({policy.mode === 'label' ? 'from the label' : 'a UUID'} under {policy.namespace})</span
          ></span
        >
        <input
          class="input mono"
          value={createIri}
          oninput={(e) => {
            createIri = e.currentTarget.value;
            createIriTouched = true;
          }}
        />
      </label>
    {/if}
    {#if createProblem}<p class="problem" role="alert">{createProblem}</p>{/if}
  </form>
  {#snippet actions()}
    <button class="btn" onclick={() => (createOpen = false)}>Cancel</button>
    <button
      class="btn primary"
      disabled={!policyReady || loading || !etag}
      type="submit"
      form="create-form">Preview</button
    >
  {/snippet}
</Modal>

<RenameIriModal
  bind:open={renameOpen}
  title="Rename {nameOf(renameFrom)}"
  formId="rename-form"
  bind:value={renameTo}
  problem={renameProblem}
  onsubmit={submitRename}
/>

<Modal bind:open={policyOpen} title="IRIs of new entities" width={520}>
  <form
    id="policy-form"
    class="dialog-form"
    onsubmit={(e) => {
      e.preventDefault();
      savePolicyDraft();
    }}
  >
    <label class="f">
      <span>Namespace</span>
      <input
        class="input mono"
        bind:value={policyDraft.namespace}
        aria-invalid={!validIri(policyDraft.namespace)}
      />
    </label>
    <fieldset class="modes">
      <legend>Local name</legend>
      <label
        ><input type="radio" bind:group={policyDraft.mode} value="label" /> From the label, such as GraduateStudent</label
      >
      <label><input type="radio" bind:group={policyDraft.mode} value="uuid" /> A random UUID</label>
    </fieldset>
    <p class="faint">
      These defaults apply only when the graph has no vocabulary policy. The server reserves catalog
      IRIs on main.
    </p>
  </form>
  {#snippet actions()}
    <button class="btn" onclick={() => (policyOpen = false)}>Cancel</button>
    <button
      class="btn primary"
      type="submit"
      form="policy-form"
      disabled={!validIri(policyDraft.namespace)}>Save</button
    >
  {/snippet}
</Modal>

<WhyDrawer
  allowRepair={canWrite}
  ds={target}
  target={whyTarget}
  {prefixes}
  onopen={(iri) => nav({ iri, view: null })}
  onclose={() => (whyTarget = null)}
/>

{#snippet comparisonControls()}
  <div class="classify-controls">
    <label
      class="check"
      title="Ask the disjunctive classifier to return proved subsumptions if the deadline stops it"
    >
      <input type="checkbox" bind:checked={explicit.partial} />
      Allow partial
    </label>
    <label class="classify-field">
      <span>Deadline (s)</span>
      <input
        class="input sm"
        type="text"
        inputmode="decimal"
        size="12"
        placeholder="Server default"
        aria-label="Classification deadline in seconds"
        aria-invalid={!!parsedDeadline.error}
        bind:value={explicit.deadline}
      />
    </label>
    <label class="classify-field">
      <span>Expansion</span>
      <select class="select sm" aria-label="Expansion strategy" bind:value={explicit.expansion}>
        <option value="cautious">Cautious</option>
        <option value="eager">Eager</option>
      </select>
    </label>
    <button
      class="btn sm ghost"
      disabled={classifying || !summary || !!parsedDeadline.error}
      onclick={() => void classify()}
      >{hierarchyMode === 'diff' && classification ? 'Re-classify' : 'Classify tree'}</button
    >
    {#if classifying}<button class="btn sm" onclick={() => explicit.abort()}
        >Cancel classification</button
      >{/if}
  </div>
  {#if parsedDeadline.error}<p class="problem pad-x" role="alert">
      {parsedDeadline.error}
    </p>{/if}
  <p class="faint pad-x small">
    Classification can be expensive. It reads the taxonomy in pages. Without partial results a
    deadline stops the run without a new tree.
  </p>

  {#if explicit.notice}<p role="status" class="small pad-x">{explicit.notice}</p>{/if}
{/snippet}
{#snippet dlList(key: DlAnswer, title: string)}
  {@const list = dlResult?.[key]}
  {#if list}
    {@const count = dlResult?.counts[key] ?? list.length}
    <section class="dl-answer" aria-label={title}>
      <h3>
        {title} <span class="faint">{count}</span>
      </h3>
      {#if list.length}
        <ul>
          {#each list as iri (iri)}
            <li>
              <button
                class="link"
                class:on={selected === iri}
                title={iri}
                onclick={() => nav({ iri, view: null })}>{nameOf(iri)}</button
              >
            </li>
          {/each}
        </ul>
        {#if count > list.length}
          <p class="faint small">The first {list.length} of {count} are shown.</p>
        {/if}
      {:else}
        <p class="faint small">None.</p>
      {/if}
    </section>
  {/if}
{/snippet}

{#snippet dlPanel()}
  <form
    class="dl-form"
    aria-label="DL query"
    onsubmit={(e) => {
      e.preventDefault();
      void runDl();
    }}
  >
    <span class="f">Class expression in Manchester syntax</span>
    <ManchesterEditor
      bind:value={dlText}
      {names}
      search={searchNames}
      label="Class expression"
      placeholder="Person and (teaches some Course)"
      multiline
      problem={dlProblem
        ? { start: dlProblem.start, end: dlProblem.end, message: dlProblem.error }
        : null}
      onsubmit={() => void runDl()}
    />
    {#if dlProblem}
      <div class="problem" role="alert">
        {dlProblem.error}
        {#if dlProblem.candidates?.length}
          <span>It could be</span>
          {#each dlProblem.candidates as c (c.iri)}
            {@const resolved =
              dlRan?.text === dlText ? resolveManchesterName(dlText, dlProblem, c.iri) : null}
            <button
              type="button"
              class="btn sm"
              disabled={!resolved || dlBusy}
              onclick={() => {
                const expression = resolved;
                if (!expression) return;
                dlText = expression;
                dlProblem = null;
                void runDl(expression);
              }}>{c.label ?? c.kind} · {c.iri}</button
            >
          {/each}
        {/if}
      </div>
    {/if}
    {#if dlError}<p class="problem" role="alert">{dlError}</p>{/if}
    <fieldset class="dl-answers">
      <legend class="faint">Answers</legend>
      {#each DL_ANSWERS as [k, label] (k)}
        <label class="check"
          ><input
            type="checkbox"
            checked={dlAnswers.includes(k)}
            onchange={(e) => toggleAnswer(k, e.currentTarget.checked)}
          />
          {label}</label
        >
      {/each}
    </fieldset>
    <div class="dl-run">
      <label class="pick">
        <span>Reasoning</span>
        <select class="input" bind:value={dlReasoning} aria-label="Reasoning">
          <option value="auto">Automatic</option>
          <option value="el">OWL 2 EL classifier</option>
          <option value="rl">OWL 2 RL rules</option>
        </select>
      </label>
      <button class="btn primary" type="submit" disabled={dlBusy || !dlText.trim()}
        >{dlBusy ? 'Running…' : 'Execute'}</button
      >
    </div>
  </form>
  {#if dlResult}
    {@const r = dlResult.reasoning}
    <section class="dl-result" aria-label="DL query answers">
      <div class="dl-label" role="status">
        <span class="badge spark">{r.title}</span>
        {#if r.complete && r.instancesComplete !== false}
          <span class="badge ok">Complete</span>
        {:else if r.complete}
          <span class="badge ok">Classes complete</span>
          <span class="badge danger">Instances possibly incomplete</span>
        {:else if r.instancesComplete === true}
          <span class="badge danger">Classes possibly incomplete</span>
          <span class="badge ok">Instances complete</span>
        {:else}
          <span class="badge danger">Possibly incomplete</span>
        {/if}
        {#if dlResult.incremental}<span class="badge">Incremental</span>{/if}
        <span class="faint small">{dlResult.elapsedMs.toFixed(1)} ms</span>
      </div>
      <p class="small muted">{sentence(r.why)}</p>
      {#each r.notes as n (n)}<p class="small muted">{sentence(n)}</p>{/each}
      {#if r.gaps.length}
        <details class="dl-gaps">
          <summary class="small"
            >{r.gapCount} {r.gapCount === 1 ? 'axiom' : 'axioms'} outside the profile</summary
          >
          <ul>
            {#each r.gaps as g, i (i)}
              <li class="small">
                <code>{g.manchester ?? g.ofn ?? ''}</code>
                <span class="faint">{g.message}</span>
              </li>
            {/each}
          </ul>
          {#if r.gapCount > r.gaps.length}
            <p class="faint small">The first {r.gaps.length} are shown.</p>
          {/if}
        </details>
      {/if}
      {#if dlResult.consistent === false}
        <p class="problem" role="alert">
          The ontology is inconsistent, so every class is a subclass of every other.
        </p>
      {:else if dlResult.satisfiable === false}
        <p class="problem" role="alert">
          The expression is unsatisfiable. It is equivalent to owl:Nothing and has no instances.
          {#if typeof dlResult.expression.json === 'string'}
            <button
              class="btn sm"
              onclick={(e) => {
                const result = dlResult;
                if (!result || typeof result.expression.json !== 'string') return;
                whyTarget = {
                  kind: 'class',
                  classIri: result.expression.json,
                  commit: result.commit,
                  profile: 'owl-rl',
                  inputs: buildClassJustificationInputs(sel.graph, sel.imports),
                  scopeNotice: classJustificationScopeNotice(
                    result.reasoning.engine === 'el' ? 'el' : undefined,
                    sel.graph,
                    sel.imports,
                  ),
                  opener: e.currentTarget,
                };
              }}>Why?</button
            >
          {/if}
        </p>
      {/if}
      {#each DL_ANSWERS as [k, label] (k)}
        {@render dlList(k, label)}
      {/each}
    </section>
  {:else if !dlProblem && !dlBusy}
    <p class="faint pad">
      Write a class expression and execute it to list its equivalent classes, superclasses,
      subclasses and instances.
    </p>
  {/if}
{/snippet}

<style>
  /* the trees take two fifths: the inferred tree sits beside the asserted one */
  .panes {
    grid-template-columns: minmax(260px, 2fr) minmax(0, 3fr);
  }
  .trees {
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .detail {
    overflow: auto;
  }
  .detail > :global(.panel-head) {
    position: sticky;
    top: 0;
    z-index: 3;
    background: var(--surface);
    border-radius: var(--r-lg) var(--r-lg) 0 0;
  }
  .onto-tabs {
    border-bottom: 1px solid var(--border);
  }
  .dl-form {
    display: grid;
    gap: 8px;
    padding: 10px;
  }
  .dl-answers {
    border: 0;
    padding: 0;
    margin: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 4px 12px;
    font-size: var(--fs-sm);
  }
  .dl-answers legend {
    font-size: var(--fs-xs);
    padding: 0;
    margin-right: 4px;
    float: left;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .dl-run {
    display: flex;
    gap: 8px;
    align-items: end;
    flex-wrap: wrap;
    justify-content: space-between;
  }
  .dl-result {
    display: grid;
    gap: 6px;
    padding: 0 10px 12px;
    min-width: 0;
  }
  .dl-label {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: center;
  }
  .dl-gaps ul {
    margin: 4px 0;
    padding-left: 18px;
    display: grid;
    gap: 3px;
  }
  .dl-gaps code {
    overflow-wrap: anywhere;
  }
  .dl-answer h3 {
    font-size: var(--fs-sm);
    font-weight: 600;
    color: var(--text-2);
    border-bottom: 1px solid var(--border);
    margin: 6px 0 4px;
  }
  .dl-answer ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 2px;
    max-height: 240px;
    overflow: auto;
  }
  .dl-answer .link {
    text-align: left;
    overflow-wrap: anywhere;
  }
  .dl-answer .link.on {
    font-weight: 600;
  }
  .tree-bar {
    display: flex;
    gap: 6px;
    align-items: center;
    padding: 8px;
    flex-wrap: wrap;
  }
  .tree-bar .input {
    flex: 1 1 10em;
    min-width: 0;
  }
  .tree-cols {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    min-width: 0;
    flex: 1;
    min-height: 0;
  }
  .tree-cols.dual {
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
  }
  .tree-col {
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .tree-cols.dual .tree-col + .tree-col {
    border-left: 1px solid var(--border);
  }
  .col-title {
    font-size: var(--fs-sm);
    font-weight: 600;
    padding: 4px 10px;
    color: var(--text-2);
    display: flex;
    gap: 6px;
    flex-wrap: wrap;
    align-items: baseline;
  }
  .col-title .faint {
    font-weight: 400;
    font-size: var(--fs-xs);
  }
  .classify-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 8px;
    padding: 0 10px 6px;
    font-size: var(--fs-xs);
  }
  .classify-field {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: var(--text-2);
  }
  .classify-status {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin: 4px 0 6px;
  }
  .warn-box {
    border: 1px solid color-mix(in srgb, var(--warn) 35%, transparent);
    background: color-mix(in srgb, var(--warn) 10%, transparent);
    color: var(--warn);
    border-radius: var(--r);
    padding: 6px 8px;
    font-size: var(--fs-xs);
    margin: 4px 0 6px;
  }
  .pad-x {
    padding: 0 10px;
  }
  .tree-scroll {
    flex: 1;
    min-height: 200px;
    overflow: auto;
    padding: 0 6px 10px;
  }
  .pad {
    padding: var(--sp-2-5) var(--sp-3);
  }
  .view-bar {
    display: flex;
    padding: 8px 10px;
    border-bottom: 1px solid var(--border);
  }
  .inferred-sup {
    font-size: var(--fs-sm);
    margin-bottom: 10px;
  }
  .link {
    border: 0;
    background: none;
    padding: 0;
    font: inherit;
    color: var(--iri);
    cursor: pointer;
  }
  .link:hover {
    text-decoration: underline;
  }
  .usage {
    display: grid;
    gap: 4px;
    margin-bottom: 12px;
  }
  .usage h3 {
    font-size: var(--fs-sm);
    font-weight: 600;
    color: var(--text-2);
    border-bottom: 1px solid var(--border);
  }
  .usage ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 3px;
  }
  .usage li {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: baseline;
    overflow-wrap: anywhere;
  }
  .small {
    font-size: var(--fs-sm);
  }
  .refs {
    display: inline-flex;
    gap: 8px;
    flex-wrap: wrap;
    font-size: var(--fs-sm);
  }
  .dialog-form {
    display: grid;
    gap: 10px;
  }
  .f {
    display: grid;
    gap: 3px;
    font-size: var(--fs-sm);
    color: var(--text-2);
    min-width: 0;
  }
  .two {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .grow {
    flex: 1 1 12em;
  }
  .modes {
    border: 0;
    padding: 0;
    margin: 0;
    display: grid;
    gap: 4px;
    font-size: var(--fs-sm);
  }
  .modes legend {
    color: var(--text-2);
    margin-bottom: 4px;
  }
  .problem {
    color: var(--danger);
    font-size: var(--fs-sm);
  }
  .hierarchy-mode {
    flex: none;
  }
  .diff-pane {
    flex: 1;
    overflow: auto;
    display: flex;
    flex-direction: column;
    min-height: 0;
    gap: 8px;
    padding-bottom: 8px;
  }
  .diff-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 4px 10px 0;
    flex-wrap: wrap;
  }
  .diff-summary {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
  }
  .why-inline {
    margin-left: 4px;
    padding: 0 5px;
    font-size: var(--fs-xs);
  }
  @media (max-width: 760px) {
    .panes {
      grid-template-columns: minmax(0, 1fr);
    }
    .tree-scroll {
      max-height: 50vh;
    }
    .tree-cols.dual {
      grid-template-columns: minmax(0, 1fr);
    }
    .tree-cols.dual .tree-col + .tree-col {
      border-left: 0;
      border-top: 1px solid var(--border);
    }
  }
</style>
