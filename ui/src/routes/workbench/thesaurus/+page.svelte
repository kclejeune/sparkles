<script lang="ts">
  import {
    PagedConceptTree,
    conceptSearch,
    incoming,
    remoteMappings,
    type Inverse,
  } from '$lib/workbench/thesaurus';
  import ValidationQueue from '$components/ValidationQueue.svelte';
  import { findingText } from '$lib/validation-queue';
  import { iriForm } from '$lib/iri-form.svelte';
  import { displayEntity } from '$lib/rdf';
  // The thesaurus editor (docs/specs/U12-ontology-workbench/SPEC.md, "SKOS and SKOS-XL
  // thesaurus editor"): the concept schemes, concepts and collections of one graph, with the
  // concept tree of a scheme read one level at a time, label search in any language, the
  // labels, links and notes of a resource, and the SKOS integrity checks of the built-in
  // shapes. Every edit is a dry run first and then one commit on the branch the page works
  // on, with If-Match naming the commit the page shows, through the ontology editor's
  // session: undo and redo by revert, session branches and live refresh.
  import { useAskContext, useAskTarget } from '$lib/ask-thread.svelte';
  import { shortLabel } from '$lib/graph';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { onMount, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import { localPolicy } from '$lib/workbench/catalog';
  import Reservation from '$lib/workbench/Reservation.svelte';
  import { auth } from '$lib/auth.svelte';
  import { branchAccess } from '$lib/workbench/access.svelte';
  import { branchParam, MAIN, onBranch } from '$lib/branches';
  import { WorkbenchSide } from '$lib/workbench-side.svelte';
  import { EditSession, startSessionBranch } from '$lib/edit-session.svelte';
  import { getForm, type FormSaveAnswer } from '$lib/forms-api';
  import { fmtInt } from '$lib/format';
  import { useCommands, usePageSearch, useProvider } from '$lib/launcher.svelte';
  import { branchProvider } from '$lib/palette.svelte';
  import {
    iriName,
    mintIri,
    renameUpdate,
    usedQuery,
    validIri,
    validLang,
    type AxiomInput,
    type Selection,
  } from '$lib/ontology';
  import {
    aboveQuery,
    ancestorsQuery,
    COLLECTION,
    collectionsQuery,
    CONCEPT,
    createConceptEdit,
    createTypedEdit,
    deleteEdit,
    detailsQuery,
    isCollection,
    isConcept,
    isScheme,
    labelMap,
    labelsQuery,
    languagesQuery,
    linkEdit,
    linkTriples,
    MAPPING_NAME,
    MAPPINGS,
    moveEdit,
    normLang,
    ORDERED,
    parseDetails,
    readHead,
    SCHEME,
    schemesQuery,
    SESSION_PREFIX,
    SKOS_GRAPHS,
    skosShapes,
    triplesEdit,
    type Details,
    type Label,
    type Link,
    type Place,
    type SearchHit,
  } from '$lib/skos';
  import Icon from '$components/Icon.svelte';
  import Modal from '$components/Modal.svelte';
  import RenameIriModal from '$components/RenameIriModal.svelte';
  import { Button } from '$components/ui/button';
  import * as DropdownMenu from '$components/ui/dropdown-menu';
  import * as Tabs from '$components/ui/tabs';
  import WorkbenchContextBar from '$components/WorkbenchContextBar.svelte';
  import WorkbenchSessionActions from '$components/WorkbenchSessionActions.svelte';
  import WorkbenchSideErrors from '$components/WorkbenchSideErrors.svelte';
  import WorkbenchStatusBanners from '$components/WorkbenchStatusBanners.svelte';
  import { validateRenameIri } from '$lib/workbench';
  import OntoPreview from '$components/OntoPreview.svelte';
  import OntoTree, { TREE_DRAG } from '$components/OntoTree.svelte';
  import ShapeForm from '$components/ShapeForm.svelte';
  import SkosLabels from '$components/SkosLabels.svelte';
  import SkosLinks from '$lib/workbench/SkosLinks.svelte';
  import EditorHistory from '$components/EditorHistory.svelte';
  import TreeCrumbs from '$components/TreeCrumbs.svelte';

  import { scrollToRow } from '$lib/level-tree.svelte';
  import { routes, THESAURUS_TABS, type ThesaurusTab } from '$lib/routes';

  const TAB_LABEL: [ThesaurusTab, string][] = [
    ['tree', 'Tree'],
    ['history', 'History'],
    ['validation', 'Validation'],
  ];

  type Tab = ThesaurusTab;
  type View = 'labels' | 'relations' | 'notes' | 'members';
  const GROUP = 'urn:x-sparkles:skos:';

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
  const sel: Selection = $derived({ graph, imports: false });
  // the page's one tab row: the tree, the history and the validation report (ROADMAP item
  // 633); the tree lists concepts or collections by a control at its top
  const tab = $derived<Tab>(
    (THESAURUS_TABS as readonly string[]).includes(q.get('tab') ?? '')
      ? (q.get('tab') as Tab)
      : 'tree',
  );
  const list = $derived<'concepts' | 'collections'>(
    q.get('kind') === 'collections' ? 'collections' : 'concepts',
  );
  const selected = $derived(q.get('iri'));
  const viewParam = $derived(q.get('view') as View | null);
  const displayLang = $derived(q.get('lang') ?? '');
  const prefixes = $derived(app.prefixes(name));
  // the entity on screen is the context of a question asked from the Ask drawer
  useAskContext(() =>
    selected
      ? {
          kind: 'entity',
          iri: selected,
          label: shortLabel(selected, prefixes),
          type: 'concept',
        }
      : null,
  );
  useAskTarget(() => ({ branch }));
  const browserLangs = $derived(iriForm.languages);
  const langs = $derived(displayLang ? [displayLang, ...browserLangs] : browserLangs);

  function withParams(over: Record<string, string | null>) {
    const p = new URLSearchParams(page.url.search);
    if (!p.get('ds') && name) p.set('ds', name);
    for (const [k, v] of Object.entries(over)) {
      if (v == null || v === '') p.delete(k);
      else p.set(k, v);
    }
    return routes.thesaurus(p.get('ds') ?? name, Object.fromEntries(p));
  }
  const nav = (over: Record<string, string | null>, replace = false) =>
    goto(withParams(over), { replace, reset: false });

  $effect(() => {
    if (name && name !== app.current && app.datasets.some((d) => d.name === name))
      app.setDataset(name);
    if (name) void app.loadPrefixes(name);
  });

  // --- what the page read -------------------------------------------------------------
  let head = $state<{ etag: string | null; commit: number } | null>(null);
  let loadError = $state<string | null>(null);
  let loading = $state(false);
  let schemes = $state<string[]>([]);
  let collections = $state<{ iri: string; ordered: boolean }[]>([]);
  let languages = $state<string[]>([]);
  let labels = $state<Map<string, Label[]>>(new Map());
  let tree = $state(new PagedConceptTree());
  let treeTick = $state(0);
  const side = new WorkbenchSide(SKOS_GRAPHS);
  const graphs = $derived(side.graphs);
  const branchList = $derived(side.branches);
  /** The commit the views show, and the target whose first read they show. */
  let shown = 0;
  let loadedTarget = $state<string | null>(null);
  let loadSeq = 0;
  let detailSeq = 0;
  /** The tree nodes that are open. */
  let opened = $state(new Set<string>());

  /** The scheme the tree shows: the URL's, else the first; `*` is every concept. */
  const schemeParam = $derived(q.get('scheme'));
  const scheme = $derived(
    schemeParam === '*' ? null : (schemeParam ?? (schemes.length ? schemes[0] : null)),
  );

  let remoteLabels = $state(new Map<string, Label[]>());
  const nameOf = (iri: string) =>
    displayEntity(
      iri,
      prefixes,
      (labels.get(iri)?.length ? labels.get(iri) : remoteLabels.get(iri))?.map((l) => ({
        '@value': l.value,
        '@language': l.lang,
      })),
      langs,
    );
  const subOf = (iri: string) =>
    iriForm.mode === 'label' && labels.get(iri)?.length ? iriName(iri, prefixes) : null;

  const select = (sparql: string) => api.select(target, sparql, { nocache: true });

  /** Read the labels of `iris` the page does not know yet, or all of them with `again`. */
  async function readLabels(iris: string[], again = false) {
    const scope = target,
      selectedGraph = graph,
      generation = loadSeq;
    const want = [...new Set(iris)].filter((i) => again || !labels.has(i));
    if (!want.length) return;
    for (let i = 0; i < want.length; i += 400) {
      const part = want.slice(i, i + 400);
      const got = labelMap(
        await api.select(scope, labelsQuery(part, selectedGraph), { nocache: true }),
      );
      if (generation !== loadSeq || scope !== target || selectedGraph !== graph) return;
      const m = new Map(labels);
      for (const iri of part) m.set(iri, got.get(iri) ?? []);
      labels = m;
    }
  }

  async function loadAll() {
    const t = target;
    if (!name) return;
    const my = ++loadSeq;
    loading = true;
    try {
      // without the tag no edit could name the commit it was made against: read-only
      const h = await readHead(t, graph).catch(() => ({ etag: null, commit: 0 }));
      const [sRows, cRows, lRows] = await Promise.all([
        select(schemesQuery(graph)),
        select(collectionsQuery(graph)),
        select(languagesQuery(graph)).catch(() => []),
      ]);
      if (my !== loadSeq) return;
      schemes = sRows.flatMap((r) => (r.s?.type === 'uri' ? [r.s.value] : []));
      collections = cRows.flatMap((r) =>
        r.c?.type === 'uri' ? [{ iri: r.c.value, ordered: Number(r.ordered?.value ?? 0) > 0 }] : [],
      );
      languages = lRows.flatMap((r) =>
        r.lang?.type === 'literal' && r.lang.value ? [r.lang.value] : [],
      );
      await loadTree(my, h.etag ? h.commit : null);
      if (my !== loadSeq) return;
      await readLabels([...schemes, ...collections.map((c) => c.iri)], true);
      head = h;
      shown = h.commit;
      loadedTarget = t;
      loadError = null;
    } catch (e) {
      if (my === loadSeq) loadError = api.errorMessage(e);
    } finally {
      if (my === loadSeq) loading = false;
    }
  }

  /** The roots of the scheme and the children of every node the tree has read. */
  let treeRun = 0;
  async function loadTree(
    my = loadSeq,
    commit: number | null | undefined = head?.etag ? head.commit : null,
  ) {
    const run = ++treeRun,
      t = target,
      g = graph,
      sc = scheme;
    const next = new PagedConceptTree();
    const at = commit == null ? undefined : 'commit:' + commit;
    await next.read(t, g, sc, null, at);
    for (const parent of opened) {
      if (my !== loadSeq || run !== treeRun) return;
      await next.read(t, g, sc, parent, at);
    }
    if (my !== loadSeq || run !== treeRun) return;
    tree = next;
    treeTick++;
    await readLabels([...next.roots, ...[...next.children.values()].flat()], true);
  }
  async function moreConcepts(parent: string | null) {
    const current = tree;
    try {
      const ids = await current.read(
        target,
        graph,
        scheme,
        parent,
        head?.etag ? 'commit:' + head.commit : undefined,
      );
      if (current !== tree) return;
      await readLabels(ids);
      if (current === tree) treeTick++;
    } catch (e) {
      if (current === tree) toasts.error('Could not read concepts', e);
    }
  }
  async function loadChildren(parents: string[]) {
    const current = tree;
    for (const id of parents) {
      if (current !== tree) return;
      if (!current.loaded(id)) await moreConcepts(id);
    }
  }

  const loadSide = () => side.load(name, branch);

  const session = new EditSession({
    reload: async () => {
      await loadAll();
      await loadDetails();
    },
    staleText: 'Another commit landed since the editor read the thesaurus.',
  });

  $effect(() => {
    void target;
    void graph;
    untrack(() => {
      head = null;
      shown = 0;
      loadedTarget = null;
      tree = new PagedConceptTree();
      labels = new Map();
      session.reset(`sparkles.skos.undo.${target}|${graph ?? ''}`);
      void loadAll();
      void loadSide();
    });
  });

  // a new scheme: its own roots
  $effect(() => {
    void schemeParam;
    untrack(() => {
      if (!loadedTarget) return;
      tree = new PagedConceptTree();
      void loadTree().catch((e) => toasts.error('Could not read the scheme', e));
    });
  });

  // --- the tree -------------------------------------------------------------------------
  function toggle(id: string) {
    const s = new Set(opened);
    if (s.has(id)) s.delete(id);
    else {
      s.add(id);
      void loadChildren([id]);
    }
    opened = s;
  }
  const visibleRoots = $derived.by(() => {
    void treeTick;
    return [...tree.roots];
  });
  const moreRoots = $derived.by(() => {
    void treeTick;
    return !!tree.clipped(null);
  });
  const kidsOf = (id: string) => (void treeTick, tree.children.get(id) ?? []);
  const moreOf = (id: string) => (void treeTick, !tree.loaded(id) && tree.count(id) > 0);
  const badgeOf = (id: string) => {
    void treeTick;
    const ps = tree.ups.get(id) ?? 0;
    const parts: string[] = [];
    if (scheme && tree.roots.includes(id) && !tree.top.has(id)) parts.push('not a top concept');
    if (ps > 1) parts.push(`${ps} broader`);

    return parts.join(' · ') || null;
  };

  /** Open the paths from the roots to `iri`. */
  async function reveal(iri: string) {
    try {
      const current = tree;
      const anc = (await select(ancestorsQuery(iri, graph))).flatMap((r) =>
        r.a?.type === 'uri' ? [r.a.value] : [],
      );
      if (current !== tree) return;
      await loadChildren(anc);
      if (current !== tree) return;
      opened = new Set([...opened, ...anc]);
      scrollToRow(iri);
    } catch {
      /* the tree stays as it is */
    }
  }

  // --- search ---------------------------------------------------------------------------
  let search = $state('');
  let searchLang = $state('');
  let hits = $state<SearchHit[]>([]);
  let searching = $state(false);
  const at = $derived(q.get('at'));
  const inferences = $derived(q.get('inferences') === 'true');
  let notice = $state('');
  let searchNext = $state<number | null>(null);
  let searchController: AbortController;
  async function find(offset = 0) {
    const signal = searchController.signal;
    searching = true;
    try {
      const page = await conceptSearch(target, search.trim(), {
        graph,
        scheme,
        lang: searchLang,
        at,
        inferences,
        offset,
        signal,
      });
      if (signal.aborted) return;
      if (!at) await readLabels(page.hits.map((h) => h.iri));
      if (signal.aborted) return;
      hits = offset ? [...hits, ...page.hits] : page.hits;
      searchNext = page.next;
      notice = page.notice;
    } catch (e) {
      if (!signal.aborted) toasts.error('The search failed.', e);
    } finally {
      if (!signal.aborted) searching = false;
    }
  }
  $effect(() => {
    void target;
    void graph;
    void scheme;
    void searchLang;
    void at;
    void inferences;
    hits = [];
    notice = '';
    searchNext = null;
    searching = !!search.trim();
    if (!search.trim()) return;
    const ctl = new AbortController();
    searchController = ctl;
    const timer = setTimeout(() => void find(), 250);
    return () => {
      clearTimeout(timer);
      ctl.abort();
    };
  });
  function pickHit(h: SearchHit) {
    search = '';
    if (at) {
      void goto(routes.browse(name, { branch, graph, at, iri: h.iri }));
      return;
    }
    void nav({ iri: h.iri, tab: null, kind: null });
    void reveal(h.iri);
  }

  // --- the selection ------------------------------------------------------------------------
  let details = $state<Details | null>(null);
  let localInverse = $state<Inverse[]>([]);
  let remoteInverse = $state<Inverse[]>([]);
  let sources = $state(new Map<string, string>());
  let remoteError = $state(false);
  let detailsError = $state<string | null>(null);
  /** The shapes the notes form reads: the dataset's when they cover the resource, else SKOS. */
  let formShapes = $state<'skos' | undefined>('skos');
  async function loadDetails() {
    const iri = selected;
    const my = ++detailSeq;
    if (!iri || !name) {
      details = null;
      return;
    }
    try {
      const rows = await select(detailsQuery(iri, graph));
      if (my !== detailSeq) return;
      const d = parseDetails(iri, rows);
      const inverse = incoming(rows, name);
      await readLabels(
        [iri, ...d.broader, ...d.narrower, ...d.related, ...d.topConceptOf, ...d.topConcepts]
          .map((l) => (typeof l === 'string' ? l : l.iri))
          .concat(
            d.inScheme,
            d.members,
            d.memberOf,
            inverse.map((l) => l.iri),
            d.mappings.map((m) => m.target),
          ),
        // an edit may have changed any of them
        true,
      );
      if (my !== detailSeq) return;
      localInverse = inverse;
      details = d;
      detailsError = null;
    } catch (e) {
      if (my === detailSeq) detailsError = api.errorMessage(e);
    }
  }
  $effect(() => {
    void selected;
    void target;
    void graph;
    untrack(() => void loadDetails());
  });
  // the dataset's own shapes when they lay out a form for the resource
  $effect(() => {
    const iri = selected;
    const ds = name;
    const b = branch;
    if (!iri || !ds) return;
    const ctl = new AbortController();
    formShapes = 'skos';
    void getForm(ds, iri, { branch: b, graph: graph ?? 'default', signal: ctl.signal })
      .then((m) => {
        if (!ctl.signal.aborted) formShapes = m.fields.length ? undefined : 'skos';
      })
      .catch(() => {});
    return () => ctl.abort();
  });
  // open the path to a selection made from a link
  $effect(() => {
    const iri = selected;
    if (iri && loadedTarget && tab === 'tree' && list === 'concepts')
      untrack(() => void reveal(iri));
  });

  const kind = $derived<'concept' | 'scheme' | 'collection' | 'other'>(
    !details
      ? 'other'
      : isCollection(details)
        ? 'collection'
        : isScheme(details) && !isConcept(details)
          ? 'scheme'
          : isConcept(details) || details.labels.length
            ? 'concept'
            : 'other',
  );
  const view = $derived<View>(
    viewParam &&
      (kind === 'collection'
        ? ['labels', 'members', 'notes']
        : kind === 'scheme'
          ? ['labels', 'relations', 'notes']
          : ['labels', 'relations', 'notes']
      ).includes(viewParam)
      ? viewParam
      : 'labels',
  );

  // --- access and the session -----------------------------------------------------------
  // Discover mappings only while their pane is open. Each readable dataset is
  // queried under its own grants. A remote label never replaces a local one.
  $effect(() => {
    const d = details,
      here = name,
      subject = selected;
    const others = app.datasets.map((x) => x.name).filter((ds) => ds !== here);
    remoteLabels = new Map();
    remoteInverse = [];
    sources = new Map();
    remoteError = false;
    if (!d || !subject || d.iri !== subject || view !== 'relations') return;
    const ctl = new AbortController();
    void (async () => {
      for (const ds of others) {
        try {
          const r = await remoteMappings(
            ds,
            subject,
            d.mappings.map((m) => m.target),
            ctl.signal,
          );
          if (ctl.signal.aborted) return;
          remoteInverse = [...remoteInverse, ...r.links];
          const m = new Map(remoteLabels),
            src = new Map(sources);
          for (const [id, lits] of r.labels)
            if (!labels.get(id)?.length && !m.get(id)?.length) {
              m.set(id, lits);
              src.set(id, ds);
            }
          remoteLabels = m;
          sources = src;
        } catch {
          if (ctl.signal.aborted) return;
          remoteError = true;
        }
      }
    })();
    return () => ctl.abort();
  });
  const currentBranch = $derived(branchList.find((b) => b.name === (branch ?? MAIN)));
  const canWrite = $derived(access.can('write'));
  const canAdmin = $derived(auth.can(name, 'admin'));
  const protectedBranch = $derived(!!currentBranch?.protected);
  /** The head could not be read, so edits could not carry `If-Match`. */
  const noHead = $derived(!!head && !head.etag);
  // until the head and its tag are read, no edit, undo or redo can name its commit
  const readonly = $derived(!canWrite || protectedBranch || !head?.etag || !!at);
  let sessionError = $state<string | null>(null);
  async function startSession() {
    sessionError = null;
    try {
      const n = await startSessionBranch(name, {
        from: branch,
        branches: branchList,
        user: auth.who?.principal?.name,
        prefix: SESSION_PREFIX,
        note: 'thesaurus editing session',
      });
      await nav({ branch: n });
    } catch (e) {
      sessionError = api.errorMessage(e);
    }
  }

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

  // the command palette (ROADMAP item 631): `/` searches the labels, and this page's commands
  let searchInput: HTMLInputElement | undefined = $state();
  usePageSearch(() => {
    if (!searchInput) return false;
    searchInput.focus();
    searchInput.select();
  });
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
      id: 'thesaurus.session',
      label: 'Start session',
      icon: 'branch',
      keywords: ['edit', 'branch'],
      subtitle: 'Edit on a branch of your own, then merge it',
      writes: true,
      active: () => !!name && canWrite && !branch,
      run: startSession,
    },
    {
      id: 'thesaurus.new.concept',
      label: 'New concept…',
      icon: 'plus',
      keywords: ['create', 'add', 'entity'],
      active: () => !!name && !readonly,
      run: () => openCreate('concept'),
    },
    {
      id: 'thesaurus.new.scheme',
      label: 'New concept scheme…',
      icon: 'plus',
      keywords: ['create', 'add'],
      active: () => !!name && !readonly,
      run: () => openCreate('scheme'),
    },
    {
      id: 'thesaurus.new.collection',
      label: 'New collection…',
      icon: 'plus',
      keywords: ['create', 'add'],
      active: () => !!name && !readonly,
      run: () => openCreate('collection'),
    },
    {
      id: 'thesaurus.checks',
      label: 'Run checks',
      icon: 'check',
      keywords: ['validate', 'quality'],
      active: () => !!name,
      run: () => (tab === 'validation' ? runChecks() : void nav({ tab: 'validation' })),
    },
    {
      id: 'thesaurus.undo',
      label: 'Undo',
      icon: 'stepBack',
      active: () => !readonly && !access.restricted && session.done.length > 0,
      run: () => void session.undoLast(),
    },
    {
      id: 'thesaurus.redo',
      label: 'Redo',
      icon: 'stepForward',
      active: () => !readonly && !access.restricted && session.undone.length > 0,
      run: () => void session.redoLast(),
    },
  ]);
  useProvider(
    branchProvider({
      list: () => branchList.map((b) => b.name),
      current: () => branch ?? MAIN,
      choose: (n) => void nav({ branch: n === MAIN ? null : n }),
    }),
  );

  const edit = (sparql: string, label: string, after?: () => void) =>
    session.edit({ kind: 'update', sparql }, label, after);
  const describe = (a: AxiomInput) => (typeof a === 'string' ? a : a.type);

  function formSaved(a: FormSaveAnswer, what: string) {
    const seq = a.committed ? a.commit.seq : null;
    session.record(seq, what);
    if (seq != null) toasts.push('success', what, `Commit ${seq}`);
    if (a.branchCreated || (a.branch && a.branch !== (branch ?? MAIN)))
      void nav({ branch: a.branch === MAIN ? null : a.branch });
    else void loadAll().then(loadDetails);
  }

  // --- moves ---------------------------------------------------------------------------
  /** Where a node of the tree hangs: under `from`, or at the top of the scheme. */
  const placeOf = (node: string, from: string | null): Place =>
    from ? { parent: from } : scheme && tree.top.has(node) ? { top: scheme } : null;

  async function move(node: string, from: string | null, to: Place, copy: boolean) {
    if (readonly) return;
    if (to && 'parent' in to) {
      try {
        const r = await api.query(target, aboveQuery(node, to.parent, graph), { nocache: true });
        if (r.boolean)
          return void toasts.push(
            'error',
            `${nameOf(to.parent)} is ${nameOf(node)} or one of its narrower concepts.`,
          );
      } catch {
        /* the dry run still shows the edit */
      }
    }
    const fromPlace = placeOf(node, from);
    if (!copy && JSON.stringify(fromPlace) === JSON.stringify(to)) return;
    const where = !to
      ? 'the top'
      : 'parent' in to
        ? nameOf(to.parent)
        : `the top of ${nameOf(to.top)}`;
    edit(
      moveEdit(node, fromPlace, to, copy, graph),
      copy
        ? `Add ${where} as a broader place of ${nameOf(node)}`
        : `Move ${nameOf(node)} under ${where}`,
      () => {
        if (to && 'parent' in to) opened = new Set([...opened, to.parent]);
      },
    );
  }
  let topOver = $state(false);

  // --- links -----------------------------------------------------------------------------
  const linkName = (p: string) =>
    ({
      broader: 'broader',
      narrower: 'narrower',
      related: 'related',
      inScheme: 'in scheme',
      topConceptOf: 'top concept of',
      hasTopConcept: 'top concept',
    })[p] ??
    MAPPING_NAME[p]?.toLowerCase() ??
    p;
  async function addLink(property: string, other: string, picked?: string) {
    const r = selected;
    if (!r) return;
    await readLabels([other]).catch(() => {});
    const n = labels.get(other)?.length ? nameOf(other) : (picked ?? nameOf(other));
    edit(
      linkEdit(r, property, other, false, graph),
      `Add ${n} as ${linkName(property)} of ${nameOf(r)}`,
    );
  }
  function removeLink(property: string, other: string) {
    if (!selected) return;
    edit(
      linkEdit(selected, property, other, true, graph),
      `Remove ${nameOf(other)} as ${linkName(property)} of ${nameOf(selected)}`,
    );
  }
  function repair(property: string, l: Link) {
    if (!selected) return;
    const ts = linkTriples(selected, property, l.iri);
    edit(
      triplesEdit([], ts, graph),
      `State both directions of ${nameOf(selected)} ${linkName(property)} ${nameOf(l.iri)}`,
    );
  }
  const strLinks = (xs: string[]): Link[] =>
    xs.map((iri) => ({ iri, forward: true, inverse: true }));
  const picker = $derived({ target, dataset: name, graph, prefixes, langs });

  // --- create, rename, delete --------------------------------------------------------------
  let createOpen = $state(false);
  let reserved = $state('');
  let policyReady = $state(false);
  let createScope = $state('');
  $effect(() => {
    if (
      createScope !== JSON.stringify([target, graph]) ||
      !canWrite ||
      protectedBranch ||
      at ||
      (noHead && !reserved)
    )
      createOpen = false;
  });
  let createKind = $state<'concept' | 'scheme' | 'collection'>('concept');
  let createAt = $state<Place>(null);
  let createLabel = $state('');
  let createLang = $state('en');
  let createIri = $state('');
  let createIriTouched = $state(false);
  let createOrdered = $state(false);
  let createProblem = $state<string | null>(null);
  const policy = $derived(localPolicy(name, scheme));
  const taken = $derived(
    (void treeTick,
    new Set([
      ...schemes,
      ...collections.map((c) => c.iri),
      ...tree.roots,
      ...[...tree.children.values()].flat(),
    ])),
  );
  $effect(() => {
    if (!createOpen || createIriTouched) return;
    createIri = mintIri(policy, createLabel, 'NamedIndividual', taken);
  });
  function openCreate(k: typeof createKind) {
    createKind = k;
    createAt =
      k !== 'concept'
        ? null
        : selected && kind === 'concept'
          ? { parent: selected }
          : scheme
            ? { top: scheme }
            : null;
    createLabel = '';
    createLang = normLang(displayLang || browserLangs[0]?.split('-')[0] || 'en');
    createIriTouched = false;
    createOrdered = false;
    createProblem = null;
    createIri = mintIri(policy, '', 'NamedIndividual', taken);
    createScope = JSON.stringify([target, graph]);
    reserved = '';
    policyReady = false;
    createOpen = true;
  }
  async function submitCreate() {
    if (!policyReady || !createOpen || readonly) return;
    const scope = createScope;
    const iri = reserved || createIri.trim();
    const label: Label = { value: createLabel.trim(), lang: normLang(createLang) };
    if (!label.value) return void (createProblem = 'Give the new resource a label.');
    if (!validIri(iri)) return void (createProblem = 'The IRI is not an absolute IRI.');
    if (!validLang(label.lang)) return void (createProblem = 'The language tag is not valid.');
    try {
      const used = await api.query(target, usedQuery(iri, graph), { nocache: true });
      if (used.boolean) return void (createProblem = 'The graph already uses this IRI.');
    } catch {
      /* the dry run still shows what the edit does */
    }
    if (!createOpen || scope !== createScope || readonly || iri !== (reserved || createIri.trim()))
      return;
    createOpen = false;
    const sparql =
      createKind === 'concept'
        ? createConceptEdit(iri, label, { scheme, at: createAt }, graph)
        : createTypedEdit(
            iri,
            createKind === 'scheme' ? SCHEME : createOrdered ? ORDERED : COLLECTION,
            label,
            graph,
          );
    const what = `Create the ${createKind === 'collection' && createOrdered ? 'ordered collection' : createKind} ${label.value}`;
    edit(sparql, what, () => {
      if (createAt && 'parent' in createAt) opened = new Set([...opened, createAt.parent]);
      void nav({
        iri,
        view: null,
        ...(createKind === 'scheme' ? { scheme: iri, tab: null, kind: null } : {}),
        ...(createKind === 'collection' ? { tab: null, kind: 'collections' } : {}),
      });
    });
  }

  let renameOpen = $state(false);
  let renameTo = $state('');
  let renameProblem = $state<string | null>(null);
  async function submitRename() {
    const from = selected;
    if (!from) return;
    const res = await validateRenameIri(target, graph, from, renameTo);
    if (!res.ok) return void (renameProblem = res.error);
    renameOpen = false;
    const to = res.to;
    edit(
      renameUpdate(from, to, graph),
      `Rename ${iriName(from, prefixes)} to ${iriName(to, prefixes)}`,
      () => void nav({ iri: to, ...(schemeParam === from ? { scheme: to } : {}) }),
    );
  }

  function remove() {
    const iri = selected;
    if (!iri) return;
    const n = details ? details.narrower.length : 0;
    edit(
      deleteEdit(iri, graph),
      `Delete ${nameOf(iri)}${n ? `, leaving its ${fmtInt(n)} narrower concepts without it` : ''}`,
      () => void nav({ iri: null, view: null }),
    );
  }

  // --- checks ---------------------------------------------------------------------------
  let report = $state<api.ShaclReport | null>(null);
  let checking = $state(false);
  let checkError = $state<string | null>(null);
  let showInfo = $state(false);
  let guard = $state<api.WriteValidation | null | undefined>(undefined);
  let activeCheck: AbortController | null = null;
  async function runChecks() {
    activeCheck?.abort();
    const request = new AbortController();
    activeCheck = request;
    const scope = target,
      selectedGraph = graph,
      commit = head?.commit;
    const current = () =>
      !request.signal.aborted &&
      scope === target &&
      selectedGraph === graph &&
      commit === head?.commit;
    checking = true;
    checkError = null;
    try {
      const shapes = await skosShapes();
      if (!current()) return;
      const r = await api.shacl(scope, shapes, {
        graph: selectedGraph ?? 'default',
        signal: request.signal,
      });
      if (!current()) return;
      report = r;
      await readLabels(
        r.results.flatMap((x) => (x.focusNode.type === 'uri' ? [x.focusNode.value] : [])),
      );
    } catch (e) {
      if (current()) checkError = api.errorMessage(e);
    } finally {
      if (activeCheck === request) checking = false;
    }
    if (current() && canAdmin) {
      const v = await api.writeValidation(scope).catch(() => undefined);
      if (current()) guard = v;
    }
  }
  $effect(() => {
    void graph;
    void head?.commit;
    report = null;
    guard = undefined;
    checkError = null;
    checking = false;
    if (tab === 'validation' && loadedTarget === target && loadedTarget)
      untrack(() => void runChecks());
    return () => activeCheck?.abort();
  });
  const severityOf = (r: api.ShaclResult) =>
    r.severity.type === 'uri' ? r.severity.value.replace(/.*#/, '') : '';
  const results = $derived(
    (report?.results ?? []).filter((r) => showInfo || severityOf(r) !== 'Info'),
  );
  async function enforce() {
    const scope = target;
    try {
      const shapes = await skosShapes();
      await api.setWriteValidation(scope, {
        language: 'shacl',
        mode: 'reject',
        baseline: 'grandfather',
        shapes: { inline: shapes },
      });
      toasts.push('success', 'Writes to this dataset now have to keep the SKOS rules.');
      const v = await api.writeValidation(scope).catch(() => undefined);
      if (scope === target) guard = v;
    } catch (e) {
      toasts.push('error', 'The write guard was not installed.', api.errorMessage(e));
    }
  }

  // Changing graph, serving branch or head discards both the draft and its check.
  const formKey = $derived(JSON.stringify([target, selected, graph, formShapes, view, head?.etag]));
  const formLock = $derived(
    access.restricted
      ? 'The page cannot confirm full graph access for form validation.'
      : readonly
        ? 'The page is read-only, so the form is too.'
        : null,
  );

  const title = $derived(selected ? nameOf(selected) : '');
  const typeBadges = $derived(
    (details?.types ?? []).map((t) => iriName(t, prefixes)).filter(Boolean),
  );
</script>

<svelte:head><title>Thesaurus{name ? ` · ${name}` : ''} | Sparkles</title></svelte:head>

<div class="page page-container workbench fill thes">
  <header class="page-head">
    <div class="title">
      <h1>Thesaurus</h1>
      <p class="muted">
        {#if head}
          {fmtInt(schemes.length)} schemes · {fmtInt(collections.length)} collections · commit {head.commit}
        {:else if !name}
          Choose a dataset in the top bar.
        {:else}
          Reading the thesaurus of {name}…
        {/if}
      </p>
    </div>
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
  </header>
  {#if name}
    <WorkbenchSideErrors
      graphsError={side.graphsError}
      branchesError={side.branchesError}
      {branch}
      onretry={() => void loadSide()}
    />
    <WorkbenchContextBar
      {graph}
      {graphs}
      {branch}
      branches={branchList}
      {prefixes}
      ongraph={(g) => nav({ graph: g, iri: null, scheme: null })}
      onbranch={(b) => nav({ branch: b })}
    >
      {#snippet afterBranch()}
        <label class="form-row">
          Labels in
          <select
            class="select"
            value={displayLang}
            onchange={(e) => nav({ lang: e.currentTarget.value || null })}
            aria-label="Label language"
          >
            <option value="">the rendering preferences</option>
            {#each languages as l (l)}<option value={l}>{l}</option>{/each}
          </select>
        </label>
        {#if head}
          <label class="form-row">
            Concept scheme
            <select
              class="select"
              value={scheme ?? '*'}
              onchange={(e) => nav({ scheme: e.currentTarget.value, iri: null })}
              aria-label="Concept scheme"
            >
              {#each schemes as s (s)}<option value={s}>{nameOf(s)}</option>{/each}
              <option value="*">All concepts</option>
            </select>
          </label>
          {#if scheme}
            <Button
              variant="secondary"
              size="sm"
              data-testid="thesaurus-scheme-details-btn"
              onclick={() => nav({ iri: scheme, view: null, tab: null, kind: null })}
              title="The scheme's labels, top concepts and notes">Scheme details</Button
            >
          {/if}
          {#if tab === 'tree'}
            <label class="form-row">
              List
              <select
                class="select"
                aria-label="List"
                value={list}
                onchange={(e) =>
                  nav({
                    kind: e.currentTarget.value === 'collections' ? 'collections' : null,
                  })}
              >
                <option value="concepts">Concepts</option>
                <option value="collections"
                  >Collections{collections.length ? ` · ${fmtInt(collections.length)}` : ''}</option
                >
              </select>
            </label>
          {/if}
          <label class="form-row small"
            ><input
              type="checkbox"
              checked={inferences}
              onchange={(e) => nav({ inferences: e.currentTarget.checked ? 'true' : null })}
            />Search inferences</label
          >
        {/if}
      {/snippet}
    </WorkbenchContextBar>
  {/if}

  <WorkbenchStatusBanners
    {name}
    {branch}
    {canWrite}
    {protectedBranch}
    {sessionError}
    sessionNotice={session.notice}
    ondismissNotice={() => (session.notice = null)}
    readonlyViews="The tree, the history and the validation report still read."
    extraNotice={noHead
      ? 'The page could not read the commit this graph is at, so it cannot guard its edits against other writers and shows the thesaurus read-only. Reload to try again.'
      : null}
    {loadError}
    loadErrorTitle="The thesaurus could not be read."
  />

  {#if name && head}
    <Tabs.Root
      value={tab}
      onValueChange={(v) => {
        if (v && v !== tab) void nav({ tab: v === 'tree' ? null : v });
      }}
      class="tw:gap-0"
    >
      <Tabs.List variant="underline" aria-label="Thesaurus views" class="tw:w-full">
        {#each TAB_LABEL as [t, l] (t)}
          <Tabs.Trigger value={t}>{l}</Tabs.Trigger>
        {/each}
      </Tabs.List>
    </Tabs.Root>
    {#if tab === 'history'}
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
            refreshKey={head?.commit ?? 0}
          />
        </div>
      </section>
    {:else}
      <div class="panes split-view">
        <section class="panel side" aria-label="Thesaurus">
          <div
            class="thesaurus-toolbar tw:flex tw:flex-wrap tw:items-center tw:gap-sp-1-5 tw:border-b tw:border-border tw:p-sp-2"
            data-testid="thesaurus-toolbar"
          >
            <input
              class="input tw:h-ctl-sm tw:min-w-0 tw:grow tw:basis-32 tw:text-sm"
              type="search"
              placeholder="Search labels in any language"
              aria-label="Search labels"
              bind:this={searchInput}
              bind:value={search}
            />
            <select
              class="select sm tw:h-ctl-sm tw:shrink-0"
              bind:value={searchLang}
              aria-label="Search language"
            >
              <option value="">any language</option>
              {#each languages as l (l)}<option value={l}>{l}</option>{/each}
            </select>
            {#if !readonly}
              <DropdownMenu.Root>
                <DropdownMenu.Trigger>
                  {#snippet child({ props })}
                    <Button
                      {...props}
                      variant="secondary"
                      size="sm"
                      class="tw:shrink-0"
                      data-testid="thesaurus-new-trigger"
                    >
                      <Icon name="plus" size={13} />
                      New
                      <Icon name="chevronDown" size={12} />
                    </Button>
                  {/snippet}
                </DropdownMenu.Trigger>
                <DropdownMenu.Content align="end" data-testid="thesaurus-new-menu">
                  <DropdownMenu.Item
                    data-testid="thesaurus-new-concept"
                    onSelect={() => openCreate('concept')}
                  >
                    <Icon name="plus" size={13} />
                    Concept
                  </DropdownMenu.Item>
                  <DropdownMenu.Item
                    data-testid="thesaurus-new-scheme"
                    onSelect={() => openCreate('scheme')}
                  >
                    <Icon name="plus" size={13} />
                    Scheme
                  </DropdownMenu.Item>
                  <DropdownMenu.Separator />
                  <DropdownMenu.Item
                    data-testid="thesaurus-new-collection"
                    onSelect={() => openCreate('collection')}
                  >
                    <Icon name="plus" size={13} />
                    Collection
                  </DropdownMenu.Item>
                </DropdownMenu.Content>
              </DropdownMenu.Root>
            {/if}
          </div>
          {#if at}<small class="tw:px-sp-2 tw:pt-sp-1"
              >Search at {at}. Results open in Browse. The tree shows the branch head.</small
            >{/if}
          {#if notice}<small class="tw:px-sp-2 tw:pt-sp-1" role="status">{notice}</small>{/if}
          {#if search.trim()}
            <div class="results" role="region" aria-label="Search results">
              {#if searching && !hits.length}<p class="faint pad">
                  <span class="spinner"></span> Searching…
                </p>{/if}
              {#if !searching && !hits.length}<p class="empty pad">No label matches.</p>{/if}
              <ul>
                {#each hits as h, i (`${h.iri}|${h.kind}|${h.label.value}|${i}`)}
                  <li>
                    <button class="hit" onclick={() => pickHit(h)}>
                      <span class="name">{at ? h.label.value : nameOf(h.iri)}</span>
                      <span class="faint small"
                        >{h.kind} “{h.label.value}”{h.label.lang ? `@${h.label.lang}` : ''}</span
                      >
                    </button>
                  </li>
                {/each}
              </ul>
              {#if searchNext != null}<button
                  class="btn"
                  disabled={searching}
                  onclick={() => find(searchNext ?? 0)}>Show more matches</button
                >{/if}
            </div>
          {:else}
            {#if tab === 'tree' && list === 'concepts'}
              <div class="tw:px-sp-2 tw:pt-sp-1-5 tw:pb-sp-1">
                <span class="faint small">
                  {fmtInt(visibleRoots.length)}
                  {scheme ? 'top concepts' : 'concepts without a broader one'}
                </span>
              </div>
              {#if scheme && !readonly}
                <div
                  class="top-drop"
                  class:over={topOver}
                  role="region"
                  aria-label="Top of the scheme"
                  ondragover={(e) => {
                    if (!e.dataTransfer?.types.includes(TREE_DRAG)) return;
                    e.preventDefault();
                    topOver = true;
                  }}
                  ondragleave={() => (topOver = false)}
                  ondrop={(e) => {
                    topOver = false;
                    const raw = e.dataTransfer?.getData(TREE_DRAG);
                    if (!raw || !scheme) return;
                    e.preventDefault();
                    const src = JSON.parse(raw) as { id: string; from: string | null };
                    void move(src.id, src.from, { top: scheme }, e.ctrlKey || e.altKey);
                  }}
                >
                  Drop a concept here to make it a top concept of {nameOf(scheme)}
                </div>
              {/if}
              <div class="tree-scroll">
                {#if tree.roots.length}
                  <OntoTree
                    label="Concepts"
                    roots={visibleRoots}
                    children={kidsOf}
                    more={moreOf}
                    clipped={(parent) => (void treeTick, parent ? tree.clipped(parent) : null)}
                    onmore={moreConcepts}
                    name={nameOf}
                    sub={subOf}
                    badge={badgeOf}
                    open={opened}
                    {selected}
                    onselect={(id) => nav({ iri: id })}
                    ontoggle={toggle}
                    ondrop={readonly
                      ? undefined
                      : (node, from, onto, copy) => void move(node, from, { parent: onto }, copy)}
                  />
                {:else}
                  <p class="empty">
                    {scheme ? 'The scheme has no concepts.' : 'The graph has no concepts.'}
                  </p>
                {/if}
              </div>
              {#if moreRoots}
                <button class="btn sm" onclick={() => moreConcepts(null)}>Show more roots</button>
              {/if}
              {#if !readonly && tree.roots.length}
                <p class="faint small pad">
                  Drag a concept onto another to move it there. Hold the copy modifier key while
                  dropping to add a broader concept and keep the old one.
                </p>
              {/if}
            {:else if tab === 'tree' && list === 'collections'}
              <ul class="plain-list tw:pt-sp-1-5" aria-label="Collections">
                {#each collections as c (c.iri)}
                  <li>
                    <button
                      class="hit"
                      class:sel={selected === c.iri}
                      onclick={() => nav({ iri: c.iri, view: null })}
                    >
                      <span class="name">{nameOf(c.iri)}</span>
                      {#if c.ordered}<span class="badge">ordered</span>{/if}
                    </button>
                  </li>
                {:else}
                  <li class="empty">The graph has no collections.</li>
                {/each}
              </ul>
            {:else}
              <div class="checks">
                <div class="tree-bar">
                  <button class="btn sm" onclick={runChecks} disabled={checking}
                    ><Icon name="refresh" size={13} /> Run the checks</button
                  >
                  <label class="small"
                    ><input type="checkbox" bind:checked={showInfo} /> Information too</label
                  >
                </div>
                {#if checking && !report}<p class="faint pad">
                    <span class="spinner"></span> Checking…
                  </p>{/if}
                {#if checkError}<p class="error-box" role="alert">{checkError}</p>{/if}
                {#if report}
                  <ValidationQueue
                    items={results}
                    text={findingText}
                    label="SKOS findings"
                    total={report.results.length}
                    >{#snippet summary(count, total)}
                      <p class="pad small" role="status" data-conforms={report!.conforms}>
                        {report!.conforms
                          ? 'The thesaurus conforms.'
                          : 'The thesaurus does not conform.'}
                        {count} visible of {total} SKOS findings.
                      </p>
                    {/snippet}{#snippet children(visible)}<ul
                        class="plain-list"
                        aria-label="Check results"
                      >
                        {#each visible as r, i (i)}
                          {@const f = r.focusNode.type === 'uri' ? r.focusNode.value : null}
                          <li class="result" data-severity={severityOf(r)}>
                            {#if f}<button class="link" onclick={() => nav({ iri: f })}
                                >{nameOf(f)}</button
                              >{:else}<span class="mono">{r.focusNode.value}</span>{/if}
                            <span class="small">{r.messages[0] ?? 'violates a shape'}</span>
                            {#if r.value}<span class="mono faint xs">{r.value.value}</span>{/if}
                          </li>
                        {/each}
                      </ul>{/snippet}</ValidationQueue
                  >
                {/if}
                {#if canAdmin && guard === null}
                  <p class="pad small">
                    The dataset has no write-time validation.
                    <button class="btn sm" onclick={enforce}
                      >Enforce the SKOS rules on writes</button
                    >
                  </p>
                {:else if guard?.language === 'combined'}
                  <p class="pad faint small">The dataset validates writes with SHACL and ShEx.</p>
                {:else if guard}
                  <p class="pad faint small">
                    The dataset validates writes with its own {guard.config.mode} guard.
                  </p>
                {/if}
              </div>
            {/if}
          {/if}
        </section>

        <section class="panel detail" aria-label="Details">
          {#if tab === 'tree' && list === 'concepts' && selected}
            <TreeCrumbs
              roots={visibleRoots}
              children={kidsOf}
              target={selected}
              name={nameOf}
              onselect={(id) => nav({ iri: id })}
            />
          {/if}
          {#if !selected}
            <div class="panel-body">
              <p class="empty">
                Choose a concept in the tree, a collection or a search result to edit it.
              </p>
            </div>
          {:else}
            <div class="panel-head entity-head">
              <div class="who">
                <h2>{title}</h2>
                <span class="mono faint iri">{selected}</span>
                <span class="kinds">
                  {#each typeBadges as t (t)}<span class="badge">{t}</span>{/each}
                </span>
              </div>
              <span class="spacer"></span>
              <a
                class="btn sm ghost"
                href={routes.browse(name, { iri: selected, graph, branch })}
                title="Open this resource's page in Browse"
                ><Icon name="book" size={13} /> Open page</a
              >
              {#if !readonly && details}
                <button
                  class="btn sm"
                  onclick={() => {
                    renameTo = selected ?? '';
                    renameProblem = null;
                    renameOpen = true;
                  }}><Icon name="pencil" size={13} /> Rename</button
                >
                <button class="btn sm danger" onclick={remove}
                  ><Icon name="trash" size={13} /> Delete</button
                >
              {/if}
            </div>
            <div class="view-bar">
              <div class="segmented" role="group" aria-label="Resource views">
                <button aria-pressed={view === 'labels'} onclick={() => nav({ view: null })}
                  >Labels{details?.labels.length ? ` ${details.labels.length}` : ''}</button
                >
                {#if kind === 'collection'}
                  <button aria-pressed={view === 'members'} onclick={() => nav({ view: 'members' })}
                    >Members{details?.members.length ? ` ${details.members.length}` : ''}</button
                  >
                {:else}
                  <button
                    aria-pressed={view === 'relations'}
                    onclick={() => nav({ view: 'relations' })}
                    >{kind === 'scheme' ? 'Top concepts' : 'Relations'}</button
                  >
                {/if}
                <button aria-pressed={view === 'notes'} onclick={() => nav({ view: 'notes' })}
                  >Notes</button
                >
              </div>
            </div>
            <div class="panel-body">
              {#if detailsError}<p class="error-box" role="alert">{detailsError}</p>{/if}
              {#if details && details.iri === selected}
                {#if view === 'labels'}
                  <SkosLabels
                    iri={selected}
                    name={title}
                    entries={details.labels}
                    {graph}
                    langs={languages}
                    {readonly}
                    onedit={edit}
                    scope={`${target}|${graph ?? ''}`}
                    isUsed={async (i) => {
                      const r = await api.query(target, usedQuery(i, graph), { nocache: true });
                      return !!r.boolean;
                    }}
                  />
                  {#if details.notations.length}
                    <p class="small">
                      <span class="faint">Notation:</span>
                      <span class="mono">{details.notations.join(', ')}</span>
                    </p>
                  {/if}
                {:else if view === 'relations' && kind === 'scheme'}
                  <SkosLinks
                    title="Top concepts"
                    id="hasTopConcept"
                    links={details.topConcepts}
                    name={nameOf}
                    sub={subOf}
                    {readonly}
                    paired
                    {picker}
                    onopen={(iri) => nav({ iri, view: null })}
                    onadd={(iri, n) => void addLink('hasTopConcept', iri, n)}
                    onremove={(iri) => removeLink('hasTopConcept', iri)}
                    onrepair={(l) => repair('hasTopConcept', l)}
                  />
                {:else if view === 'relations'}
                  <div class="relations">
                    <SkosLinks
                      title="Broader"
                      id="broader"
                      links={details.broader}
                      name={nameOf}
                      sub={subOf}
                      {readonly}
                      paired
                      {picker}
                      onopen={(iri) => nav({ iri, view: null })}
                      onadd={(iri, n) => void addLink('broader', iri, n)}
                      onremove={(iri) => removeLink('broader', iri)}
                      onrepair={(l) => repair('broader', l)}
                    />
                    <SkosLinks
                      title="Narrower"
                      id="narrower"
                      links={details.narrower}
                      name={nameOf}
                      sub={subOf}
                      {readonly}
                      paired
                      {picker}
                      onopen={(iri) => nav({ iri, view: null })}
                      onadd={(iri, n) => void addLink('narrower', iri, n)}
                      onremove={(iri) => removeLink('narrower', iri)}
                      onrepair={(l) => repair('narrower', l)}
                    />
                    <SkosLinks
                      title="Related"
                      id="related"
                      links={details.related}
                      name={nameOf}
                      sub={subOf}
                      {readonly}
                      paired
                      {picker}
                      onopen={(iri) => nav({ iri, view: null })}
                      onadd={(iri, n) => void addLink('related', iri, n)}
                      onremove={(iri) => removeLink('related', iri)}
                      onrepair={(l) => repair('related', l)}
                    />
                    {#each MAPPINGS as m (m)}
                      <SkosLinks
                        title={MAPPING_NAME[m]}
                        id={m}
                        links={strLinks(
                          details.mappings.filter((x) => x.property === m).map((x) => x.target),
                        )}
                        name={nameOf}
                        sub={(iri) => iriName(iri, prefixes)}
                        {readonly}
                        {picker}
                        extra={(iri) => sources.get(iri) ?? null}
                        onopen={(iri) =>
                          sources.has(iri)
                            ? goto(routes.browse(sources.get(iri)!, { iri }))
                            : nav({ iri, view: null })}
                        onadd={(iri, n) => void addLink(m, iri, n)}
                        onremove={(iri) => removeLink(m, iri)}
                      />
                    {/each}
                    {#if remoteError}<p class="warn-text">
                        Some datasets could not be checked for mappings.
                      </p>{/if}
                    {#if localInverse.length || remoteInverse.length}
                      <section aria-label="Incoming mappings">
                        <h3>Incoming mappings</h3>
                        {#each [...localInverse, ...remoteInverse] as link, i (i)}
                          <p>
                            <a
                              href={routes.browse(link.dataset, {
                                iri: link.iri,
                                ...(link.dataset === name ? { branch, graph } : {}),
                              })}>{nameOf(link.iri)}</a
                            >
                            · {link.dataset} · {MAPPING_NAME[link.property]} → {title}
                          </p>
                        {/each}
                      </section>
                    {/if}
                    <SkosLinks
                      title="In scheme"
                      id="inScheme"
                      links={strLinks(details.inScheme)}
                      name={nameOf}
                      sub={subOf}
                      {readonly}
                      picker={{ ...picker }}
                      onopen={(iri) => nav({ scheme: iri, iri, view: null })}
                      onadd={(iri, n) => void addLink('inScheme', iri, n)}
                      onremove={(iri) => removeLink('inScheme', iri)}
                    />
                    <SkosLinks
                      title="Top concept of"
                      id="topConceptOf"
                      links={details.topConceptOf}
                      name={nameOf}
                      sub={subOf}
                      {readonly}
                      paired
                      {picker}
                      onopen={(iri) => nav({ scheme: iri, iri, view: null })}
                      onadd={(iri, n) => void addLink('topConceptOf', iri, n)}
                      onremove={(iri) => removeLink('topConceptOf', iri)}
                      onrepair={(l) => repair('topConceptOf', l)}
                    />
                    {#if details.memberOf.length}
                      <SkosLinks
                        title="Member of"
                        id="memberOf"
                        links={strLinks(details.memberOf)}
                        name={nameOf}
                        sub={subOf}
                        readonly
                        onopen={(iri) => nav({ iri, view: null, tab: null, kind: 'collections' })}
                      />
                    {/if}
                  </div>
                {:else if view === 'members' || view === 'notes'}
                  {#if formLock}<p class="notice small" role="status">{formLock}</p>{/if}
                  {#key formKey}
                    <fieldset class="form-lock" disabled={!!formLock}>
                      <ShapeForm
                        ds={name}
                        iri={selected}
                        {branch}
                        {prefixes}
                        {title}
                        shapes={formShapes}
                        graph={graph ?? 'default'}
                        ifMatch={head?.etag ?? undefined}
                        groups={formShapes === 'skos'
                          ? view === 'members'
                            ? [`${GROUP}Members`]
                            : [`${GROUP}Notes`, `${GROUP}Documentation`]
                          : undefined}
                        onsaved={(a) =>
                          formSaved(
                            a,
                            view === 'members'
                              ? `Edit the members of ${title}`
                              : `Edit the notes of ${title}`,
                          )}
                      />
                    </fieldset>
                  {/key}
                {/if}
              {:else if !detailsError}
                <p class="faint"><span class="spinner"></span> Reading the resource…</p>
              {/if}
            </div>
          {/if}
        </section>
      </div>
    {/if}
  {:else if loading}
    <p class="faint"><span class="spinner"></span> Reading the thesaurus…</p>
  {:else if !name}
    <p class="empty">Choose a dataset to edit its thesaurus.</p>
  {/if}
</div>

<OntoPreview
  bind:open={session.previewOpen}
  title={session.previewTitle}
  {target}
  {sel}
  op={session.previewOp}
  etag={head?.etag ?? null}
  head={head?.commit ?? null}
  {describe}
  oncommitted={(op, a) => void session.committed(op, a)}
  onstale={() => void session.stale()}
/>

<Modal
  bind:open={createOpen}
  title="New {createKind === 'scheme' ? 'concept scheme' : createKind}"
  width={520}
>
  <form
    id="skos-create-form"
    class="dialog-form"
    onsubmit={(e) => {
      e.preventDefault();
      void submitCreate();
    }}
  >
    {#if createKind === 'concept'}
      <p class="muted">
        {#if createAt && 'parent' in createAt}
          Under <strong>{nameOf(createAt.parent)}</strong>
        {:else if createAt}
          A top concept of <strong>{nameOf(createAt.top)}</strong>
        {:else}
          Without a scheme or a broader concept
        {/if}
        {#if createAt && 'parent' in createAt && scheme}
          <button class="btn ghost sm" type="button" onclick={() => (createAt = { top: scheme! })}
            >At the top</button
          >
        {/if}
      </p>
    {/if}
    <div class="two">
      <label class="f grow">
        <span>Preferred label</span>
        <!-- svelte-ignore a11y_autofocus -->
        <input class="input" bind:value={createLabel} autofocus required />
      </label>
      <label class="f">
        <span>Language</span>
        <input
          class="input"
          bind:value={createLang}
          size="6"
          aria-invalid={!validLang(normLang(createLang))}
        />
      </label>
    </div>
    {#if createKind === 'collection'}
      <label class="small"><input type="checkbox" bind:checked={createOrdered} /> Ordered</label>
    {/if}
    {#if createOpen}
      <Reservation
        {target}
        {graph}
        label={createLabel}
        bind:ready={policyReady}
        bind:reserved
        refresh={async () => {
          await loadAll();
          if (loadError || loading || !head?.etag)
            throw new Error(loadError ?? 'The current graph revision could not be confirmed.');
        }}
      />
    {/if}
    {#if policyReady && !reserved}
      <label class="f">
        <span>IRI <span class="faint">(under {policy.namespace})</span></span>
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
      disabled={!policyReady || loading || !head?.etag}
      type="submit"
      form="skos-create-form">Preview</button
    >
  {/snippet}
</Modal>

<RenameIriModal
  bind:open={renameOpen}
  title="Rename {title}"
  formId="skos-rename-form"
  bind:value={renameTo}
  problem={renameProblem}
  onsubmit={submitRename}
/>

<style>
  .notice {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    padding: var(--sp-1-5) var(--sp-2-5);
    border-radius: var(--r);
    background: var(--spark-soft);
    font-size: var(--fs-sm);
  }
  .panes {
    grid-template-columns: minmax(260px, 2fr) minmax(0, 3fr);
  }
  .side {
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .side > :global(*) {
    flex: none;
  }
  .side > .tree-scroll,
  .side > .results,
  .side > :global(.plain-list),
  .side > :global(.checks) {
    flex: 1 1 auto;
    min-height: 120px;
    overflow: auto;
  }
  .detail {
    overflow: auto;
  }
  .grow {
    flex: 1 1 12em;
  }
  .tree-scroll,
  .results {
    overflow: auto;
    padding: 0 var(--sp-1-5) var(--sp-2-5);
  }
  .top-drop {
    margin: 0 8px 6px;
    padding: 4px 8px;
    border: 1px dashed var(--border-strong);
    border-radius: var(--r);
    font-size: var(--fs-xs);
    color: var(--text-3);
  }
  .top-drop.over {
    border-color: var(--spark);
    background: var(--spark-soft);
  }
  .results ul,
  .plain-list {
    list-style: none;
    margin: 0;
    padding: 0 6px;
  }
  .hit {
    display: flex;
    gap: 8px;
    align-items: baseline;
    flex-wrap: wrap;
    width: 100%;
    border: 0;
    background: none;
    padding: 3px 6px;
    font: inherit;
    text-align: left;
    color: var(--text);
    cursor: pointer;
    border-radius: var(--r-sm);
  }
  .hit:hover {
    background: var(--hover);
  }
  .hit.sel {
    background: var(--spark-soft);
  }
  .result {
    display: flex;
    gap: 6px;
    flex-wrap: wrap;
    align-items: baseline;
    padding: 3px 6px;
    border-bottom: 1px solid var(--border);
    overflow-wrap: anywhere;
  }
  .result[data-severity='Violation'] .small {
    color: var(--danger);
  }
  .badge {
    font-size: var(--fs-xs);
    color: var(--spark-ink);
    background: var(--spark-soft);
    border-radius: 999px;
    padding: 0 6px;
  }
  .pad {
    padding: 6px 10px;
  }
  .entity-head .who {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .form-lock {
    border: 0;
    margin: 0;
    padding: 0;
    min-width: 0;
  }
  .entity-head h2 {
    font-size: var(--fs-lg);
  }
  .entity-head .iri {
    font-size: var(--fs-xs);
    overflow-wrap: anywhere;
  }
  .kinds {
    display: flex;
    gap: 4px;
    flex-wrap: wrap;
  }
  .view-bar {
    display: flex;
    padding: 8px 10px;
    border-bottom: 1px solid var(--border);
  }
  .relations {
    display: grid;
    gap: 2px;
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
  .small {
    font-size: var(--fs-sm);
  }
  .xs {
    font-size: var(--fs-xs);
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
  .problem {
    color: var(--danger);
    font-size: var(--fs-sm);
  }
  @media (max-width: 760px) {
    .panes {
      grid-template-columns: minmax(0, 1fr);
    }
    .tree-scroll,
    .results {
      max-height: 50vh;
    }
  }
</style>
