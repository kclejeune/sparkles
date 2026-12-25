<script lang="ts">
  import PageActions from '$components/PageActions.svelte';
  import { routes } from '$lib/routes';
  // Similar: nearest neighbours by `spk:vectorSearch` (docs/API.md "Vector similarity").
  // Pick a vector index (or a predicate without one), then search from an entity's own
  // vector or from a pasted vector. The URL keeps the dataset, the index or predicate,
  // the entity and the controls (`?ds=&index=&predicate=&iri=&k=&metric=&ef=&exact=`).
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { onMount, untrack } from 'svelte';
  import * as api from '$lib/api';
  import type { Term } from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { readScope, resourceParams, scopedStatement } from '$lib/explore-scope';
  import {
    compareSearch,
    hitSignals,
    recallSignals,
    rememberVector,
    restoreVector,
  } from '$lib/retrieval';
  import { buildTextQuery } from '$lib/textsearch';
  import { recall, recallUnavailable, type RecallResult } from '$lib/ask-api';
  import HitAttribution from '$components/HitAttribution.svelte';
  import RecallView from '$components/RecallView.svelte';
  import { branchParam, onBranch } from '$lib/branches';
  import * as ex from '$lib/explore';
  import { fmtBytes, fmtInt, fmtMs } from '$lib/format';
  import { shortLabel } from '$lib/graph';
  import { displayIri, sparqlIri } from '$lib/rdf';
  import { LatestRun } from '$lib/supersede';
  import {
    abbreviateVector,
    buildVectorSearch,
    fmtScore,
    MAX_EF,
    metricInfo,
    METRICS,
    parseVector,
    parseVectorInput,
    resolvePredicate,
    scoreBars,
    searchModeText,
    VECTOR_DATATYPE,
    vectorErrorHint,
    rankedSearch,
    type Metric,
    type VectorSearchQuery,
    type VectorSearchResult,
  } from '$lib/vectors';
  import Icon from '$components/Icon.svelte';
  import TermView from '$components/TermView.svelte';

  const KS = [5, 10, 20, 50, 100];

  const family = $derived(app.current);
  const selectedBranch = $derived(branchParam(page.url.searchParams.get('branch')));
  const ds = $derived(family ? onBranch(family, selectedBranch) : null);
  const prefixes = $derived(app.prefixes(family));
  const params = page.url.searchParams;
  const graph = $derived(page.url.searchParams.get('graph') || undefined);
  const at = $derived(page.url.searchParams.get('at') || undefined);
  const actor = $derived(
    JSON.stringify([auth.who?.principal.kind, auth.who?.principal.name, auth.who?.principal.owner]),
  );
  const scope = $derived({ ds, graph, at, actor });
  type Kind = 'text' | 'vector' | 'hybrid' | 'recall';
  const initial = params.get('mode');
  let kind = $state<Kind>(
    initial === 'text' || initial === 'hybrid' || initial === 'recall' ? initial : 'vector',
  );
  const needsVector = $derived(kind === 'vector' || kind === 'hybrid');
  let words = $state(params.get('q') ?? '');
  let textStatus = $state<api.TextStatus | null>();
  let textError = $state('');
  async function loadText(name: string) {
    const owns = statusRuns.claim('text');
    textStatus = undefined;
    textError = '';
    try {
      const status = await api.textStatus(name);
      if (owns() && ds === name) textStatus = status;
    } catch (e) {
      if (owns() && ds === name) textError = api.errorMessage(e);
    }
  }

  // --- the dataset's indexes ---------------------------------------------------------
  let vstatus = $state<api.VectorStatus | null>(null);
  let vstatusError = $state<string | null>(null);
  const statusRuns = new LatestRun();

  async function loadStatus(name: string) {
    const owns = statusRuns.claim('status');
    try {
      const s = await api.vectorStatus(name);
      if (!owns() || ds !== name) return;
      vstatus = s;
      vstatusError = null;
    } catch (e) {
      if (!owns() || ds !== name) return;
      // a server without vector indexes still searches predicates
      const none = e instanceof api.ApiError && (e.status === 404 || e.status === 501);
      vstatus = none
        ? { budgetBytes: 0, usedBytes: 0, generation: '', indexes: [], predicates: [] }
        : null;
      vstatusError = none ? null : api.errorMessage(e);
    }
  }

  // the target: `index:NAME`, `pred:IRI` (packed without an index) or `other`
  let target = $state(
    params.get('index')
      ? `index:${params.get('index')}`
      : params.get('predicate')
        ? `pred:${params.get('predicate')}`
        : '',
  );
  let otherPredicate = $state('');

  // a dataset from the URL (a link from the explorer or the dataset page)
  {
    const urlDs = params.get('ds');
    if (urlDs && urlDs !== app.current) app.setDataset(urlDs);
  }
  let previousScope: string | undefined;
  $effect(() => {
    const { ds: name } = scope;
    statusRuns.abortAll();
    suggestRuns.abortAll();
    clearTimeout(suggestTimer);
    suggestions = [];
    vstatusError = null;
    vstatus = null;
    if (!auth.loaded || !name) return;
    const key = JSON.stringify(scope);
    if (previousScope && previousScope !== key) {
      target = '';
      entityText = '';
      vectorText = '';
      referenceError = '';
    }
    previousScope = key;
    void loadStatus(name);
    void loadText(name);
  });

  const indexes = $derived(vstatus?.indexes ?? []);
  const packed = $derived(
    (vstatus?.predicates ?? []).filter((p) => !indexes.some((i) => i.predicate === p.predicate)),
  );

  // with nothing chosen, the first index; a predicate from the URL is searched through
  // its index when it has one, and is typed in as another predicate when it is not listed
  $effect(() => {
    if (!vstatus) return;
    const t = target;
    untrack(() => {
      if (t.startsWith('pred:')) {
        const iri = t.slice(5);
        const ix = indexes.find((i) => i.predicate === iri);
        if (ix) target = `index:${ix.name}`;
        else if (!packed.some((p) => p.predicate === iri)) {
          otherPredicate = displayIri(iri, prefixes);
          target = 'other';
        }
      } else if (t.startsWith('index:') && !indexes.some((i) => `index:${i.name}` === t)) {
        target = '';
      }
      if (target) return;
      if (indexes.length) target = `index:${indexes[0].name}`;
      else if (packed.length) target = `pred:${packed[0].predicate}`;
      else target = 'other';
    });
  });

  const chosenIndex = $derived(
    target.startsWith('index:') ? indexes.find((i) => `index:${i.name}` === target) : undefined,
  );
  const predicate = $derived.by((): string | null => {
    if (chosenIndex) return chosenIndex.predicate;
    if (target.startsWith('pred:')) return target.slice(5);
    if (target === 'other') return resolvePredicate(otherPredicate, prefixes);
    return null;
  });
  const packedDims = $derived(
    packed.find((p) => p.predicate === predicate)?.dimensions.map((d) => d.dimension) ?? [],
  );
  /** The dimension a query must have, when an index fixes it. */
  const wantDim = $derived(chosenIndex?.dimension ?? null);

  // --- controls ----------------------------------------------------------------------
  const urlK = Number(params.get('k'));
  let k = $state(KS.includes(urlK) ? urlK : 10);
  const urlMetric = params.get('metric') as Metric | null;
  let metric = $state<Metric | null>(urlMetric && METRICS.includes(urlMetric) ? urlMetric : null);
  let efText = $state(params.get('ef') ?? '');
  let exact = $state(params.get('exact') === 'true');

  // the index's metric unless one was picked
  const usedMetric = $derived<Metric>(metric ?? chosenIndex?.metric ?? 'cosine');
  const hnsw = $derived(chosenIndex?.hnsw ?? null);
  const efValue = $derived.by(() => {
    const t = efText.trim();
    if (!t) return { ok: true as const, ef: undefined };
    const n = Number(t);
    return Number.isInteger(n) && n >= 1 && n <= MAX_EF
      ? { ok: true as const, ef: n }
      : { ok: false as const, ef: undefined };
  });

  // --- the query: an entity or a vector ----------------------------------------------
  let mode = $state<'entity' | 'vector'>(
    params.get('iri') || !params.has('vector') ? 'entity' : 'vector',
  );
  let entityText = $state(params.get('iri') ?? '');
  let vectorText = $state('');
  let referenceError = $state('');
  const vectorScope = $derived(
    JSON.stringify([actor, ds, at, graph, target === 'other' ? 'pred:' + predicate : target]),
  );
  let restored = false;
  $effect(() => {
    const ref = params.get('vector');
    if (!ref || restored || !auth.loaded || !predicate) return;
    restored = true;
    const value = restoreVector(vectorScope, ref);
    if (value) vectorText = value;
    else referenceError = 'Vector unavailable in this tab or scope. Paste it again.';
  });

  const entity = $derived(resolvePredicate(entityText, prefixes));
  const parsed = $derived(mode === 'vector' ? parseVectorInput(vectorText) : null);

  // completion of the entity input, by label or IRI
  let suggestions = $state<ex.SearchHit[]>([]);
  const suggestRuns = new LatestRun();
  let suggestTimer: ReturnType<typeof setTimeout> | undefined;
  function suggest() {
    clearTimeout(suggestTimer);
    suggestRuns.abortAll();
    const selected = scope;
    const text = entityText.trim();
    if (!ds || text.length < 2 || /^<|^https?:/.test(text)) {
      suggestions = [];
      return;
    }
    const name = ds;
    suggestTimer = setTimeout(async () => {
      const owns = suggestRuns.claim('suggest');
      try {
        const hits = await ex.search(name, text, undefined, readScope(selected.graph, selected.at));
        if (owns() && selected === scope && text === entityText.trim()) suggestions = hits;
      } catch {
        if (owns()) suggestions = [];
      }
    }, 250);
  }

  // the entity's vectors under the predicate: how many, and of which dimension
  type EntityVectors = { iri: string; predicate: string; values: string[] };
  let entityVectors = $state<EntityVectors | null>(null);
  /** Why they could not be read; a search from the URL waits for a retry. */
  let entityVectorsError = $state<string | null>(null);
  let entityVectorsRetry = $state(0);
  let vectorChoice = $state(0);
  const entityRuns = new LatestRun();
  $effect(() => {
    const iri = needsVector && mode === 'entity' ? entity : null;
    const selected = scope;
    void entityVectorsRetry;
    entityRuns.abortAll();
    entityVectors = null;
    entityVectorsError = null;
    vectorChoice = 0;
    const p = predicate;
    const name = ds;
    if (!iri || !p || !name) return;
    const owns = entityRuns.claim('entity');
    const t = setTimeout(async () => {
      try {
        const rows = await api.select(
          name,
          `SELECT ?v WHERE { ${sparqlIri(iri)} ${sparqlIri(p)} ?v . FILTER(DATATYPE(?v) = <${VECTOR_DATATYPE}>) } LIMIT 20`,
          readScope(selected.graph, selected.at),
        );
        if (!owns() || selected !== scope) return;
        entityVectors = {
          iri,
          predicate: p,
          values: rows.flatMap((r) => (r.v?.type === 'literal' ? [r.v.value] : [])),
        };
        const choice = Number(params.get('choice'));
        vectorChoice =
          iri === params.get('iri') &&
          Number.isInteger(choice) &&
          choice >= 0 &&
          choice < entityVectors.values.length
            ? choice
            : 0;
      } catch (e) {
        if (owns()) entityVectorsError = api.errorMessage(e);
      }
    }, 250);
    return () => clearTimeout(t);
  });
  const ownVectors = $derived(
    entityVectors && entityVectors.iri === entity && entityVectors.predicate === predicate
      ? entityVectors.values
      : null,
  );
  const ownDims = $derived(
    ownVectors?.map((v) => parseVector(v)?.length ?? null).filter((n) => n != null) ?? [],
  );

  const unavailable = $derived(ds && kind === 'recall' ? recallUnavailable(ds) : null);
  /** What is wrong with the query, in words; null when it can run. */
  const problem = $derived.by((): string | null => {
    if (!ds) return 'Pick a dataset.';
    if (unavailable) return unavailable;
    if (kind !== 'vector' && !words.trim()) return 'Enter search text.';
    if (!needsVector) return null;
    if (!predicate) return target === 'other' ? 'Type the embedding predicate.' : 'Pick an index.';
    if (!efValue.ok) return `ef is a whole number from 1 to ${MAX_EF}.`;
    if (mode === 'entity') {
      if (!entity)
        return entityText.trim() ? 'Not an IRI or a known prefixed name.' : 'Type an entity.';
      if (ownVectors && ownVectors.length === 0)
        return 'This entity has no vector under the predicate.';
      const d = ownDims[ownVectors && ownVectors.length > 1 ? vectorChoice : 0];
      if (wantDim != null && d != null && d !== wantDim)
        return `The entity's vector has ${d} dimensions, and the index holds ${wantDim}.`;
      return null;
    }
    if (!parsed?.ok) return parsed?.message ?? 'Paste a vector.';
    if (wantDim != null && parsed.values.length !== wantDim)
      return `The vector has ${parsed.values.length} dimensions, and the index holds ${wantDim}.`;
    return null;
  });

  /** The search the form describes, and the entity left out of the results. */
  const search = $derived.by((): { q: VectorSearchQuery; self: string | null } | null => {
    if (problem || !predicate) return null;
    const common = {
      predicate,
      k,
      metric: usedMetric,
      hybridText: kind === 'hybrid' ? words.trim() : undefined,
      ...(hnsw && efValue.ef != null ? { ef: efValue.ef } : {}),
      ...(hnsw && exact ? { exact: true } : {}),
    };
    if (mode === 'entity' && entity) {
      // an entity with several vectors is searched by the one picked
      const several = ownVectors && ownVectors.length > 1;
      return {
        q: {
          ...common,
          query: several ? { lexical: ownVectors[vectorChoice] } : { entity },
          skipSelf: true,
        },
        self: entity,
      };
    }
    if (parsed?.ok) return { q: { ...common, query: { lexical: parsed.lexical } }, self: null };
    return null;
  });

  // --- running -----------------------------------------------------------------------
  let result = $state<VectorSearchResult | null>(null);
  let recalled = $state<RecallResult | null>(null);
  let comparison = $state<Awaited<ReturnType<typeof compareSearch>> | null>(null);
  let submitted = $state('');
  const resultAt = $derived(
    (result?.commit ?? recalled?.commit) != null
      ? 'commit:' + (result?.commit ?? recalled?.commit)
      : at,
  );
  const form = $derived(
    JSON.stringify([
      scope,
      kind,
      words,
      k,
      needsVector
        ? [target, predicate, mode, entityText, vectorText, vectorChoice, usedMetric, efText, exact]
        : null,
    ]),
  );
  $effect(() => {
    void form;
    runs.abortAll();
    ctl?.abort();
    searching = false;
    ran = null;
    result = null;
    comparison = null;
    recalled = null;
    submitted = '';
    error = null;
    labels = new Map();
  });
  /** The search that produced `result`. */
  let ran = $state<{ q: VectorSearchQuery; self: string | null } | null>(null);
  let labels = $state<Map<string, string>>(new Map());
  let error = $state<{ title: string; hint?: string } | null>(null);
  let searching = $state(false);
  let elapsed = $state(0);
  const runs = new LatestRun();
  let ctl: AbortController | null = null;

  function syncUrl() {
    const p = new URLSearchParams();
    if (family) p.set('ds', family);
    if (selectedBranch) p.set('branch', selectedBranch);
    if (graph) p.set('graph', graph);
    if (at) p.set('at', at);
    if (kind !== 'vector') p.set('mode', kind);
    if (kind !== 'vector') p.set('q', words.trim());
    if (chosenIndex) p.set('index', chosenIndex.name);
    else if (predicate) p.set('predicate', predicate);
    if (needsVector && mode === 'entity' && entity) {
      p.set('iri', entity);
      if (vectorChoice) p.set('choice', String(vectorChoice));
    }
    if (needsVector && mode === 'vector') {
      const ref = rememberVector(vectorScope, vectorText);
      referenceError = ref ? '' : 'Session storage unavailable. This vector cannot be restored.';
      if (ref) p.set('vector', ref);
    }
    if (k !== 10) p.set('k', String(k));
    if (metric) p.set('metric', metric);
    if (efValue.ef != null) p.set('ef', String(efValue.ef));
    if (exact) p.set('exact', 'true');
    goto(`${resolve('/similar')}?${p}`, { replaceState: true, keepFocus: true, noScroll: true });
  }

  async function run(compare = false) {
    const s = needsVector ? search : null;
    const name = ds;
    if (!name || problem || (needsVector && !s)) return;
    const request = runs.claim('search');
    const key = form;
    const owns = () => request() && key === form;
    ctl?.abort();
    const c = (ctl = new AbortController());
    searching = true;
    error = null;
    comparison = null;
    result = null;
    recalled = null;
    submitted = '';
    labels = new Map();
    syncUrl();
    const t0 = performance.now();
    try {
      if (kind === 'recall') {
        const answer = await recall(
          name,
          {
            query: words.trim(),
            graphs: graph ? [graph] : undefined,
            at,
            seedLimit: Math.min(k, 50),
          },
          c.signal,
        );
        if (owns()) recalled = answer;
        return;
      }
      const query = s
        ? buildVectorSearch({ ...s.q, exact: compare ? false : s.q.exact })
        : buildTextQuery(words, { limit: k });
      const pair =
        compare && s ? await compareSearch(name, s.q, s.self, graph, at, c.signal) : null;
      const r =
        pair?.candidate ??
        (await rankedSearch(name, query, k, s?.self ?? null, {
          ...readScope(graph, at),
          signal: c.signal,
        }));
      if (!owns()) return;
      elapsed = performance.now() - t0;
      result = r;
      comparison = pair;
      submitted = query;
      ran = s;
      const iris = r.hits.flatMap((h) => (h.term.type === 'uri' ? [h.term.value] : []));
      const l = await ex
        .labels(name, iris, { ...readScope(graph, resultAt), signal: c.signal })
        .catch(() => new Map<string, string>());
      if (owns()) labels = l;
    } catch (e) {
      if (owns() && !c.signal.aborted) error = vectorErrorHint(e);
    } finally {
      if (owns()) searching = false;
    }
  }

  // an entity from the URL searches as soon as the form can run
  let autoRun = $state(!!params.get('iri'));
  $effect(() => {
    if (!auth.loaded || !autoRun || !search) return;
    // wait for the entity's vectors, so several of them are told apart
    if (mode === 'entity' && ownVectors == null) return;
    autoRun = false;
    untrack(() => void run());
  });

  onMount(() => () => {
    runs.abortAll();
    statusRuns.abortAll();
    suggestRuns.abortAll();
    entityRuns.abortAll();
    ctl?.abort();
    clearTimeout(suggestTimer);
  });

  function searchFrom(iri: string) {
    mode = 'entity';
    entityText = iri;
    autoRun = true;
  }

  function openInQuery() {
    if (!submitted) return;
    const self = ran?.self;
    const statement =
      ran && self
        ? submitted.replace(' WHERE {', () => ` WHERE {\n  FILTER(?s != ${sparqlIri(self)})`) +
          `\nLIMIT ${ran.q.k}`
        : submitted;
    app.queryBranch = selectedBranch ?? '';
    app.queryAt = resultAt ?? '';
    app.pendingQuery = { query: scopedStatement(statement, graph), title: 'Similar' };
    goto(resolve('/query'));
  }

  /** What the search on screen read, for each hit's breakdown. */
  const readState = $derived({ graph, branch: selectedBranch, at: resultAt });
  const info = $derived(
    kind === 'vector'
      ? metricInfo(ran?.q.metric ?? usedMetric)
      : { label: kind === 'text' ? 'Text' : 'Hybrid', score: 'score', better: 'higher' },
  );
  const bars = $derived(
    result
      ? scoreBars(
          result.hits.map((h) => h.score),
          kind === 'vector' ? (ran?.q.metric ?? usedMetric) : 'dot',
        )
      : [],
  );
  const timing = $derived(
    result
      ? `${fmtMs(elapsed)}${result.ms != null ? ` (${fmtMs(result.ms)} on the server)` : ''}`
      : '',
  );
  const exploreHref = (iri: string) =>
    `${resolve('/explore')}?${resourceParams(ds ?? '', iri, graph, resultAt)}`;
  const datasetHref = $derived(
    ds ? resolve('/datasets/[name]', { name: family ?? ds }) : resolve('/datasets'),
  );
  const vectorLabel = (t: Term | undefined) =>
    t?.type === 'literal' ? abbreviateVector(t.value, 8, t.datatype) : '';
  import { useCommands, useSearchField } from '$lib/launcher.svelte';
  useSearchField('[data-similar-search]');
  useCommands(() => [
    {
      id: 'similar.find',
      label: 'Find similar entities',
      run: () => document.querySelector<HTMLElement>('[data-similar-search]')?.focus(),
    },
    {
      id: 'similar.run',
      label: 'Run similarity search',
      active: () => !!ds && !problem && !searching,
      run: () => run(),
    },
  ]);
</script>

<svelte:head><title>Similar{ds ? ` · ${ds}` : ''} | Sparkles</title></svelte:head>

<div class="page-container">
  <header class="page-head">
    <div>
      <h1>Similar</h1>
      <p class="muted">
        Search {graph ?? 'the dataset'} · {at ?? 'head'}
        {#if ds}in <span class="mono">{ds}</span>{/if}
      </p>
    </div>
    {#if ds && chosenIndex && !at && !graph}
      <PageActions>
        <a
          class="btn"
          data-primary
          href={routes.similarMap(family, {
            branch: selectedBranch,
            index: chosenIndex.name,
          })}><Icon name="map" size={14} /> Embedding map</a
        >
      </PageActions>
    {/if}
  </header>

  <div class="layout">
    <section class="panel query" aria-label="Query">
      <div class="panel-head"><h2>Query</h2></div>
      <form
        class="panel-body form"
        onsubmit={(e) => {
          e.preventDefault();
          void run();
        }}
      >
        <label class="field"
          >Retrieval
          <select class="select" bind:value={kind}>
            <option value="vector">Vector</option>
            <option value="text">Text</option>
            <option value="hybrid">Hybrid</option>
            <option value="recall">Recall</option>
          </select>
        </label>
        {#if unavailable}
          <p class="muted">{unavailable}</p>
        {:else if kind !== 'vector'}
          <label class="field"
            >Search text<input class="input" data-similar-search bind:value={words} /></label
          >
          <p class="small faint">
            Live text index · {textError ||
              (textStatus === undefined
                ? 'checking'
                : textStatus === null
                  ? 'disabled'
                  : textStatus.state +
                    ' · commit ' +
                    textStatus.seq +
                    ' of ' +
                    textStatus.storeSeq)}
          </p>
        {/if}
        {#if needsVector}
          {#if referenceError}<p role="alert">{referenceError}</p>{/if}
          {#if vstatusError}
            <div class="error-box small">{vstatusError}</div>
          {/if}
          <label class="field">
            Index
            <select class="select" bind:value={target} aria-label="Index">
              {#each indexes as i (i.name)}
                <option value="index:{i.name}"
                  >{i.name} · {displayIri(i.predicate, prefixes)} · {i.dimension} dims, {i.metric}{i.state !==
                  'ready'
                    ? ` (${i.state})`
                    : ''}</option
                >
              {/each}
              {#each packed as p (p.predicate)}
                <option value="pred:{p.predicate}"
                  >{displayIri(p.predicate, prefixes)} · no index · {p.dimensions
                    .map((d) => d.dimension)
                    .join(', ')} dims</option
                >
              {/each}
              <option value="other">Another predicate…</option>
            </select>
          </label>
          {#if target === 'other'}
            <label class="field">
              Predicate
              <input
                class="input mono"
                bind:value={otherPredicate}
                placeholder="ex:embedding"
                spellcheck="false"
                autocomplete="off"
              />
            </label>
          {/if}
          {#if chosenIndex}
            <div class="idx">
              <span class="t-iri mono pred" title={chosenIndex.predicate}
                >{displayIri(chosenIndex.predicate, prefixes)}</span
              >
              <span class="chips">
                <span class="chip">{chosenIndex.dimension} dims</span>
                <span class="chip">{chosenIndex.metric}</span>
                {#if chosenIndex.model}<span class="chip model">{chosenIndex.model}</span>{/if}
                <span
                  class="badge {chosenIndex.state === 'ready'
                    ? 'ok'
                    : chosenIndex.state === 'building'
                      ? 'warn'
                      : 'danger'}">{chosenIndex.state}</span
                >
              </span>
              <span class="faint small"
                >Live generation {chosenIndex.generation} · {chosenIndex.generation ===
                vstatus?.generation
                  ? 'current'
                  : 'stale'} · {chosenIndex.overlay.pending ?? 0} pending · {fmtInt(
                  chosenIndex.rows,
                )} rows · {chosenIndex.hnsw
                  ? `HNSW M ${chosenIndex.hnsw.m}, efSearch ${chosenIndex.hnsw.efSearch}`
                  : 'no graph, exact'} · {fmtBytes(
                  chosenIndex.memory.segmentBytes + chosenIndex.memory.hnswBytes,
                )}</span
              >
            </div>
          {:else if packedDims.length}
            <p class="faint small">
              No index: searches scan the {packedDims.join(', ')}-dimensional vectors exactly.
            </p>
          {:else if vstatus && !indexes.length}
            <p class="faint small">
              This dataset has no vector index, so searches scan exactly. <a href={datasetHref}
                >Create one on the dataset page.</a
              >
            </p>
          {/if}

          <div class="segmented" role="radiogroup" aria-label="Search from">
            <button
              type="button"
              role="radio"
              aria-checked={mode === 'entity'}
              onclick={() => (mode = 'entity')}>Entity</button
            >
            <button
              type="button"
              role="radio"
              aria-checked={mode === 'vector'}
              onclick={() => (mode = 'vector')}>Vector</button
            >
          </div>

          {#if mode === 'entity'}
            <label class="field">
              Entity <span class="faint">(an IRI, a prefixed name, or a label to look up)</span>
              <input
                class="input mono"
                data-similar-search
                bind:value={entityText}
                oninput={suggest}
                list="similar-entities"
                placeholder="ex:alice"
                spellcheck="false"
                autocomplete="off"
              />
              <datalist id="similar-entities">
                {#each suggestions as h (h.iri)}<option value={h.iri}
                    >{h.label ?? displayIri(h.iri, prefixes)}</option
                  >{/each}
              </datalist>
            </label>
            {#if ownVectors && ownVectors.length > 1}
              <label class="field">
                Vector <span class="faint">(the entity has {ownVectors.length})</span>
                <select class="select" bind:value={vectorChoice}>
                  {#each ownVectors as v, i (i)}<option value={i}>{abbreviateVector(v, 4)}</option
                    >{/each}
                </select>
              </label>
            {:else if ownVectors?.length === 1}
              <p class="faint small mono vecline">{abbreviateVector(ownVectors[0], 6)}</p>
            {:else if entityVectorsError}
              <p class="error-box" role="alert">
                <strong>Could not read the entity's vectors.</strong>
                {entityVectorsError}
                <button class="btn sm" type="button" onclick={() => entityVectorsRetry++}
                  >Retry</button
                >
              </p>
            {/if}
          {:else}
            <label class="field">
              Vector <span class="faint">(a JSON array or a spk:vector literal)</span>
              <textarea
                class="textarea"
                rows="4"
                data-similar-search
                bind:value={vectorText}
                placeholder="[0.12, -0.03, 0.4, …]"
                spellcheck="false"
                aria-invalid={!!vectorText.trim() && !parsed?.ok}></textarea>
            </label>
            {#if parsed?.ok}
              <p class="small" class:faint={wantDim == null || parsed.values.length === wantDim}>
                {parsed.values.length} dimensions{#if wantDim != null && parsed.values.length !== wantDim}<span
                    class="bad"
                  >
                    · the index holds {wantDim}</span
                  >{/if}
              </p>
            {:else if vectorText.trim() && parsed}
              <p class="small bad">{parsed.message} At character {parsed.offset + 1}.</p>
            {/if}
          {/if}
        {/if}
        <div class="controls">
          <label class="form-row">
            Results
            <select class="select sm" bind:value={k}>
              {#each KS as n (n)}<option value={n}>{n}</option>{/each}
            </select>
          </label>
          {#if needsVector}<div class="segmented" role="radiogroup" aria-label="Metric">
              {#each METRICS as m (m)}
                <button
                  type="button"
                  role="radio"
                  aria-checked={usedMetric === m}
                  title="{metricInfo(m).label}: {metricInfo(m).better} is closer{chosenIndex &&
                  chosenIndex.metric !== m
                    ? '. Not the index’s metric, so the search is exact.'
                    : ''}"
                  onclick={() => (metric = m === chosenIndex?.metric ? null : m)}>{m}</button
                >
              {/each}
            </div>
            {#if hnsw}
              <label class="form-row" title="HNSW candidates. More raise recall and latency.">
                ef
                <input
                  class="input sm ef"
                  inputmode="numeric"
                  bind:value={efText}
                  placeholder={String(hnsw.efSearch)}
                  aria-label="ef"
                  aria-invalid={!efValue.ok}
                  disabled={exact}
                />
              </label>
              <label class="check" title="Search all vectors instead of the graph">
                <input type="checkbox" bind:checked={exact} /> Exact
              </label>
            {/if}
          {/if}
        </div>
        <div class="row">
          {#if needsVector && problem && (mode === 'vector' ? vectorText.trim() : entityText.trim())}
            <span class="faint small">{problem}</span>
          {/if}
          <span class="spacer"></span>
          {#if needsVector && hnsw}<button
              type="button"
              class="btn"
              disabled={!search || searching}
              onclick={() => void run(true)}>Compare exact and approximate</button
            >{/if}
          <button
            class="btn primary"
            type="submit"
            disabled={!!problem || (needsVector && !search) || searching}
          >
            {#if searching}<span class="spinner"></span>{:else}<Icon name="search" size={14} />{/if}
            Search
          </button>
        </div>
      </form>
    </section>

    <section class="panel results" aria-label="Similar results">
      <div class="panel-head">
        <h2>Results</h2>
        {#if result}<span class="count-badge">{result.hits.length}</span>{/if}
        <span class="spacer"></span>
        {#if submitted}
          <button class="btn sm" onclick={openInQuery} title="Open the SPARQL of this search"
            ><Icon name="query" size={13} /> Open in query editor</button
          >
        {/if}
      </div>
      {#if error}
        <div class="panel-body">
          <div class="error-box">
            <strong>{error.title}</strong>
            {#if error.hint}<div class="muted">{error.hint}</div>{/if}
          </div>
        </div>
      {:else if recalled}
        <p class="panel-body">
          Commit {recalled.commit ?? 'unknown'} · {recalled.entities.length} entities{recalled.truncated
            ? ' · partial recall'
            : ''}
        </p>
        <RecallView
          result={recalled}
          {prefixes}
          onopen={(iri) => goto(exploreHref(iri))}
          attribution={(e) => recallSignals(e, readState)}
        />
      {:else if result}
        {#if comparison}
          <section class="panel-body" aria-label="Ranking comparison">
            {#if kind === 'hybrid'}
              <h3>Fused ranking comparison</h3>
              <p>
                Overlap and misses use the combined text and vector results. The methods below
                describe the vector search.
              </p>
            {/if}
            <strong
              >Overlap {comparison.overlap} of {comparison.total} · Misses {comparison.misses
                .length}</strong
            >
            <p>
              Candidate · {result.mode ? searchModeText(result.mode) : 'method unreported'} · {result.ms ==
              null
                ? 'time unreported'
                : fmtMs(result.ms)}. Reference · {comparison.exact.mode
                ? searchModeText(comparison.exact.mode)
                : 'exact requested'} · {comparison.exact.ms == null
                ? 'time unreported'
                : fmtMs(comparison.exact.ms)}.
            </p>
            {#if result.mode?.method !== 'hnsw'}<p>
                Approximation was not confirmed by the server.
              </p>{/if}
            {#each comparison.misses as miss (miss)}<p class="mono">{miss}</p>{/each}
          </section>
        {/if}
        <p class="panel-body small">
          {ds} · {graph ?? 'default view'} · commit {result.commit ?? 'unknown'}. Bars are relative
          to this result set.
        </p>
        {#if result.hits.length === 0}
          <p class="panel-body faint">No matches in this scope.</p>
        {:else}
          <div class="table-wrap">
            <table class="data hits">
              <thead>
                <tr>
                  <th class="rank">#</th>
                  <th>Entity</th>
                  <th class="score" title="{info.label}: {info.better} is closer"
                    >{info.score} {info.better === 'lower' ? '↓' : '↑'}</th
                  >
                  <th class="vec"
                    >{kind === 'hybrid'
                      ? 'Text rank / vector rank'
                      : kind === 'text'
                        ? 'Matched text'
                        : 'Matched vector'}</th
                  >
                  <th class="actions"><span class="sr">Actions</span></th>
                </tr>
              </thead>
              <tbody>
                {#each result.hits as h, i (i)}
                  <tr>
                    <td class="rank faint">{i + 1}</td>
                    <td class="ent">
                      {#if h.term.type === 'uri'}
                        {@const iri = h.term.value}
                        <a class="t-iri" href={exploreHref(iri)} title={iri}
                          >{labels.get(iri) ?? shortLabel(iri, prefixes)}</a
                        >
                        <div class="iri mono faint">{displayIri(iri, prefixes)}</div>
                      {:else}
                        <TermView term={h.term} {prefixes} />
                      {/if}
                      <HitAttribution
                        signals={hitSignals(h, i + 1, {
                          ...readState,
                          kind: ran ? (ran.q.hybridText ? 'hybrid' : 'vector') : 'text',
                          metric: ran?.q.metric,
                          selfLeftOut: !!ran?.self,
                        })}
                        subject={h.term.type === 'uri'
                          ? (labels.get(h.term.value) ?? shortLabel(h.term.value, prefixes))
                          : `result ${i + 1}`}
                      />
                    </td>
                    <td class="score">
                      <span class="val mono">{fmtScore(h.score)}</span>
                      <span class="track"
                        ><span class="bar" style:width="{bars[i] * 100}%"></span></span
                      >
                    </td>
                    <td
                      class="vec mono faint"
                      title={h.vector?.type === 'literal' ? h.vector.value : undefined}
                      >{kind === 'hybrid'
                        ? `${h.textRank ?? '—'} / ${h.vectorRank ?? '—'}`
                        : kind === 'text'
                          ? h.literal
                          : vectorLabel(h.vector)}</td
                    >
                    <td class="actions">
                      <div class="cell-actions">
                        {#if h.term.type === 'uri'}
                          {@const iri = h.term.value}
                          <a
                            class="btn sm ghost icon"
                            href={exploreHref(iri)}
                            title="Open in Explore"
                            aria-label="Open {shortLabel(iri, prefixes)} in Explore"
                            ><Icon name="explore" size={13} /></a
                          >
                          {#if needsVector}<button
                              class="btn sm ghost icon"
                              title="Search from here"
                              aria-label="Search from {shortLabel(iri, prefixes)}"
                              onclick={() => searchFrom(iri)}
                              ><Icon name="target" size={13} /></button
                            >{/if}
                        {/if}
                      </div>
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/if}
        <p class="foot faint small">
          {info.label}{info.better === 'lower'
            ? ' distance: lower is closer'
            : ': higher is closer'}.
          {ran?.self ? 'The query entity is left out.' : ''}
          {timing}
          {#if result.mode}
            · <span class="mono" title="How the server ran the search"
              >{searchModeText(result.mode)}</span
            >
            {result.mode.scored != null
              ? `· ${fmtInt(result.mode.scored)} of ${fmtInt(result.mode.rows ?? 0)} rows scored`
              : ''}
          {/if}
        </p>
      {:else if searching}
        <div class="panel-body row faint"><span class="spinner"></span> Searching…</div>
      {:else}
        <div class="panel-body empty faint">
          <Icon name="target" size={22} />
          <p>
            Search from an entity's vector, or paste a vector. Results link to Explore, and any of
            them can be the next query.
          </p>
        </div>
      {/if}
    </section>
  </div>
</div>

<style>
  /* the query beside its results, both as tall as the taller */
  .layout {
    display: grid;
    grid-template-columns: minmax(280px, 380px) minmax(0, 1fr);
    gap: var(--gap);
    align-items: stretch;
  }
  .form {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 12px;
    font-size: var(--fs-sm);
  }
  .form p {
    margin: 0;
  }
  .idx {
    display: grid;
    gap: 4px;
    min-width: 0;
  }
  .pred {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    align-items: center;
  }
  .chip {
    padding: 1px 7px;
    border-radius: 10px;
    font-size: 11px;
    background: color-mix(in srgb, var(--iri) 10%, transparent);
  }
  .chip.model {
    background: color-mix(in srgb, var(--literal) 12%, transparent);
  }
  .form > .segmented {
    justify-self: start;
  }
  .controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px 12px;
  }
  .ef {
    width: 64px;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    color: var(--text-2);
    cursor: pointer;
  }
  .check input {
    margin: 0;
    accent-color: var(--iri);
  }
  .vecline {
    overflow-wrap: anywhere;
  }
  .small {
    font-size: 11px;
  }
  .bad {
    color: var(--danger);
  }
  .table-wrap {
    overflow-x: auto;
  }
  .hits {
    table-layout: fixed;
    font-size: var(--fs-sm);
  }
  .hits th.rank,
  .hits td.rank {
    width: 34px;
    text-align: right;
  }
  .hits th.score {
    width: 26%;
    text-align: right;
  }
  .hits th.vec {
    width: 30%;
  }
  .hits th.actions {
    width: 64px;
  }
  .ent {
    overflow: hidden;
  }
  .ent a {
    text-decoration: none;
    font-weight: 500;
  }
  .ent a:hover {
    text-decoration: underline;
  }
  .ent .iri,
  td.vec {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11px;
  }
  td.score {
    text-align: right;
  }
  .val {
    display: block;
  }
  .track {
    display: flex;
    justify-content: flex-end;
    height: 4px;
    margin-top: 3px;
    border-radius: 2px;
    background: var(--surface-3);
    overflow: hidden;
  }
  .bar {
    display: block;
    height: 100%;
    border-radius: 2px;
    background: var(--literal);
    opacity: 0.7;
  }
  td.actions {
    white-space: nowrap;
    text-align: right;
  }
  a.btn {
    text-decoration: none;
  }
  .sr {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip: rect(0 0 0 0);
  }
  .foot {
    margin: 0;
    padding: 8px 14px 12px;
  }
  .empty {
    display: grid;
    justify-items: center;
    gap: 6px;
    padding: 32px 14px;
    text-align: center;
  }
  .empty p {
    margin: 0;
    max-width: 420px;
  }
  @media (max-width: 900px) {
    .layout {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  @media (max-width: 760px) {
    .hits th.vec,
    td.vec {
      display: none;
    }
    .hits th.score {
      width: 34%;
    }
  }
</style>
