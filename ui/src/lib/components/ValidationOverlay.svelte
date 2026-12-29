<script lang="ts" module>
  import type { Term } from '$lib/api';
  /** A drawn node the overlay may validate. */
  export type OverlayNode = { id: string; term: Term; label: string };
</script>

<script lang="ts">
  /**
   * The validation overlay of Explore (docs/specs/U07-data-quality-and-schema-diagram.md
   * §11): validates the drawn nodes against the write-time guard, a shapes graph of the
   * dataset or the Validate panel's shapes, badges the nodes through GraphView, lists the
   * nodes with results, and opens a node's results with the triples involved and a
   * suggested fix that is previewed as a dry run before it can run.
   */
  import { untrack } from 'svelte';
  import * as api from '$lib/api';
  import { splitTarget } from '$lib/branches';
  import { fmtInt } from '$lib/format';
  import { displayIri, displayTerm, termKey, type PrefixMap } from '$lib/rdf';
  import { load } from '$lib/storage';
  import { readShaclSyntax, shaclSyntaxKey } from '$lib/shacl';
  import { isAbort } from '$lib/supersede';
  import { hasPlaceholder, suggestFix, type FixGraph } from '$lib/fixes';
  import {
    badges as toBadges,
    countsText,
    confirmedReceipt,
    confirmHead,
    branchRevision,
    applyUpdate,
    type Revision,
    fixGraph,
    sourceFixGraph,
    focusable,
    groupResults,
    MARK,
    MAX_DRAWN,
    PANEL_LIMIT,
    previewUpdate,
    probeGuard,
    resolution,
    resultsByNode,
    validateNodes,
    type Badge,
    type GuardProbe,
    type OverlaySource,
    type VResult,
    type WritePreview,
  } from '$lib/validation-overlay';
  import { hasReceiptFields, sameRevision } from '$lib/reviewed-revision';
  import DiffLines from './DiffLines.svelte';
  import Icon from './Icon.svelte';
  import ValidationTraceStrip from './ValidationTraceStrip.svelte';

  type SourceKind = 'guard' | 'graph' | 'editor';

  let {
    target,
    items,
    prefixes,
    at = '',
    readOnly = false,
    paused = false,
    head = null,
    selectedId = null,
    onselect,
    onshowtriples,
    onopenquery,
    auto = false,
    on = true,
    sourceKind = $bindable('guard'),
    graphIri = $bindable(''),
    probe = $bindable(null),
    probeFor = $bindable(''),
    hasEditor = $bindable(false),
    live = $bindable(false),
    badges = $bindable(new Map()),
    marked = $bindable(null),
  }: {
    /** The execution target, including the branch on every non-main request. */
    target: string;
    /** The drawn nodes. */
    items: OverlayNode[];
    prefixes: PrefixMap;
    /** The state the canvas shows (`at=`); the head when empty. */
    at?: string;
    /** A history or comparison view cannot preview or apply a head-only update. */
    readOnly?: boolean;
    /** The time slider is playing: no validation until it stops (U10 §4.3). */
    paused?: boolean;
    /** The head commit, so that a write validates the drawn nodes again. */
    head?: number | null;
    selectedId?: string | null;
    onselect?: (id: string) => void;
    /** Draw the triples of a result and return the elements to mark. */
    onshowtriples?: (r: VResult) => { nodes: string[]; edges: string[] };
    /** Open an update in the query page's editor. */
    onopenquery?: (text: string) => void;
    /** On by default: show and validate only when the dataset has a guard (§11.2). */
    auto?: boolean;
    /** The validation lens is on (U07 §11.2): the overlay validates and draws. */
    on?: boolean;
    /** Where the shapes come from, which the lens menu's source picker sets. */
    sourceKind?: SourceKind;
    /** The shapes graph of the `graph` source. */
    graphIri?: string;
    /** What the overlay found out about the dataset's guard, for the lens menu. */
    probe?: GuardProbe | null;
    /** The execution target `probe` describes. */
    probeFor?: string;
    /** The Validate panel has shapes, for the source picker. */
    hasEditor?: boolean;
    /** Whether the overlay shows and validates. */
    live?: boolean;
    badges?: Map<string, Badge>;
    marked?: { nodes: string[]; edges: string[] } | null;
  } = $props();

  // --- the source -----------------------------------------------------------------
  const { name: family, branch } = $derived(splitTarget(target));
  const targetLabel = $derived(`${family} / ${branch}`);
  let probeError = $state<string | null>(null);
  function readEditor() {
    const text = load<string | null>(`sparkles.shacl.${family}`, null);
    return text
      ? { shapes: text, syntax: readShaclSyntax(load<unknown>(shaclSyntaxKey(family), null)) }
      : null;
  }
  let editorVersion = $state(0);
  const editorShapes = $derived.by(() => {
    void editorVersion;
    return readEditor();
  });
  function editorChanged(e: StorageEvent) {
    if (!e.key || e.key === `sparkles.shacl.${family}` || e.key === shaclSyntaxKey(family))
      editorVersion++;
  }
  // A change in this tab does not fire a storage event. Check again after pending reads.
  function sourceCurrent(src: OverlaySource) {
    if (src.kind !== 'editor') return true;
    const now = readEditor();
    if (src.shapes === now?.shapes && src.syntax === now.syntax) return true;
    editorVersion++;
    return false;
  }

  // Keep the serving identity for as long as the graph configuration, even
  // when changing lenses, shapes or time discards the current results.
  let expected: Revision | undefined;
  /** Where the guard's results live, for suggested fixes (`choose` until known). */
  let guardGraph = $state<FixGraph>('choose');
  /** Whether the server serves the union as the default graph, null until known. */
  let unionDefault = $state<boolean | null>(null);
  const graphOfFix = $derived<FixGraph>(sourceFixGraph(sourceKind, guardGraph, unionDefault));

  $effect(() => {
    const name = target;
    probe = null;
    probeFor = '';
    probeError = null;
    expected = undefined;
    guardGraph = 'choose';
    unionDefault = null;
    const ctl = new AbortController();
    probeGuard(name, ctl.signal)
      .then(async (p) => {
        if (ctl.signal.aborted || target !== name) return;
        if (p.state !== 'restricted' && p.state !== 'unavailable') {
          const identity =
            p.state === 'shacl'
              ? p.revision
              : await branchRevision(name, ctl.signal).catch(() => undefined);
          // Read the graph settings between the identity check and the first
          // focused report. Without an identity, leave graph choice explicit.
          const settings = identity
            ? await api.writeValidationState(name, ctl.signal).catch(() => null)
            : null;
          if (ctl.signal.aborted || target !== name) return;
          expected = identity;
          if (settings) {
            const { validation: w, unionDefaultGraph } = settings;
            unionDefault = unionDefaultGraph;
            const config =
              w?.language === 'combined'
                ? w.config.guards.find((guard) => guard.language === p.state)
                : w?.config;
            guardGraph = config ? fixGraph(config.dataGraph, unionDefaultGraph) : 'choose';
          }
        }
        probe = p;
        probeFor = name;
        // without a guard the editor's shapes are the source (§11.2)
        if (p.state === 'none') sourceKind = editorShapes ? 'editor' : 'graph';
        else sourceKind = 'guard';
      })
      .catch((e) => {
        if (!isAbort(e) && !ctl.signal.aborted && target === name) probeError = api.errorMessage(e);
      });
    return () => ctl.abort();
  });

  const lang = $derived<'shacl' | 'shex'>(
    sourceKind === 'guard' && probe?.state === 'shex' ? 'shex' : 'shacl',
  );
  const source = $derived.by((): OverlaySource | null => {
    if (sourceKind === 'guard')
      return probe?.state === 'shacl' || probe?.state === 'shex' ? { kind: 'guard' } : null;
    if (sourceKind === 'graph') return graphIri ? { kind: 'graph', iri: graphIri } : null;
    return editorShapes ? { kind: 'editor', ...editorShapes } : null;
  });
  const available = $derived(
    probeFor === target &&
      probe != null &&
      probe.state !== 'restricted' &&
      probe.state !== 'unavailable',
  );
  const isLive = $derived(on && (!auto || probe?.state === 'shacl' || probe?.state === 'shex'));
  $effect(() => {
    hasEditor = !!editorShapes;
  });
  $effect(() => {
    live = isLive;
  });

  // --- validating ---------------------------------------------------------------------
  let results = $state<VResult[]>([]);
  let validating = $state(false);
  let progress = $state<{ done: number; total: number } | null>(null);
  let error = $state<string | null>(null);
  let validatedAt = $state.raw<{
    at: string;
    nodes: number;
    source: OverlaySource;
    revision: Revision;
  } | null>(null);
  let ctl: AbortController | null = null;

  const drawn = $derived(new Set(items.map((n) => n.id)));
  const targets = $derived(focusable(items.map((n) => n.term)));
  const targetKey = $derived(targets.map(termKey).sort().join('\n'));

  async function run(src: OverlaySource, nodes: api.Term[], state: string) {
    ctl?.abort();
    ctl = new AbortController();
    const signal = ctl.signal;
    validating = true;
    error = null;
    progress = { done: 0, total: nodes.length };
    try {
      const { results: rs, revision } = await validateNodes(target, src, lang, nodes, {
        expected,
        at: state || undefined,
        signal,
        onbatch: (so, done, total) => {
          if (signal.aborted) return;
          results = [...so];
          progress = { done, total };
        },
      });
      if (signal.aborted || !revision) return;
      expected ??= revision;
      results = rs;
      validatedAt = { at: state, nodes: nodes.length, source: src, revision };
    } catch (e) {
      if (isAbort(e) || signal.aborted) return;
      results = [];
      validatedAt = null;
      error = api.errorMessage(e);
      if (e instanceof api.ApiError && e.status === 507)
        error = `Validation went over the server's limit, so the badges are hidden. ${error}`;
    } finally {
      if (!signal.aborted) {
        validating = false;
        progress = null;
      }
    }
  }

  // validate when the drawn nodes, the source, the state or the head change
  $effect(() => {
    void targetKey;
    void head;
    const src = source;
    const state = at;
    // a run for the earlier drawing, source or state never finishes into this one
    untrack(() => {
      ctl?.abort();
      ctl = null;
      validating = false;
      progress = null;
    });
    if (!src || !available || !isLive) {
      untrack(() => {
        results = [];
        validatedAt = null;
        marked = null;
      });
      return;
    }
    // Never offer a result from one shapes source under another source's data graph.
    const last = untrack(() => validatedAt);
    if (last?.at !== state || last.source !== src) {
      results = [];
      marked = null;
    }
    // No fix belongs to the next report until its last batch has arrived.
    validatedAt = null;
    if (paused) return;
    const nodes = untrack(() => targets);
    if (!nodes.length) {
      results = [];
      return;
    }
    // a short pause lets an expansion or a slider settle first
    const t = setTimeout(() => void run(src, nodes, state), 150);
    return () => clearTimeout(t);
  });
  $effect(() => () => ctl?.abort());

  const byNode = $derived(resultsByNode(results, drawn));
  $effect(() => {
    badges = toBadges(byNode);
  });
  const withResults = $derived(
    items.filter((n) => byNode.has(n.id)).sort((a, b) => a.label.localeCompare(b.label)),
  );

  // --- the results panel ------------------------------------------------------------
  let openId = $state<string | null>(null);
  const openNode = $derived(openId ? items.find((n) => n.id === openId) : undefined);
  const openResults = $derived(openId ? (byNode.get(openId) ?? []) : []);
  let panel: HTMLElement | undefined = $state();

  let suggestion = 0;
  export function open(id: string) {
    suggestion++;
    openId = id;
    fix = null;
    queueMicrotask(() => panel?.querySelector<HTMLElement>('h3')?.focus());
  }
  function close() {
    suggestion++;
    openId = null;
    fix = null;
    marked = null;
  }
  $effect(() => {
    // the drawn node went away
    if (openId && !drawn.has(openId)) close();
  });

  function showTriples(r: VResult) {
    marked = onshowtriples?.(r) ?? null;
  }

  // --- a suggested fix ----------------------------------------------------------------
  // A change of target destroys the overlay. Retire pending reads on leaving the
  // writable head too, without cancelling a write the server may already have made.
  const writable = $derived(
    isLive && available && source && !at && !readOnly && !paused
      ? { target, source, graph: graphOfFix, controller: new AbortController() }
      : null,
  );
  $effect(() => {
    const scope = writable;
    fix = null;
    return () => scope?.controller.abort();
  });
  let fix = $state<{
    r: VResult;
    revision: Revision;
    text: string;
    edit: number;
    preview: { report: WritePreview; canApply: boolean; text: string; edit: number } | null;
    unknown: boolean;
    busy: boolean;
    error: string | null;
    receipt: api.Receipt | null;
  } | null>(null);

  const revision = $derived(
    validatedAt?.source === source && validatedAt.at === at ? validatedAt.revision : null,
  );
  async function suggest(r: VResult) {
    const scope = writable;
    const checked = revision;
    if (!scope || !checked || !sourceCurrent(scope.source)) return;
    const ticket = ++suggestion;
    fix = null;
    const { signal } = scope.controller;
    let values: api.Term[] | undefined;
    const tooMany =
      r.kind === 'maxCount' ||
      (r.kind === 'cardinality' && r.max != null && (r.count ?? 0) > r.max);
    if (tooMany && r.path && r.focus.type === 'uri' && scope.graph !== 'choose') {
      const pattern = `<${r.focus.value}> <${r.path}> ?v`;
      try {
        const rows = await api.select(
          scope.target,
          `SELECT ?v WHERE { ${scope.graph ? `GRAPH <${scope.graph}> { ${pattern} }` : pattern} } LIMIT 50`,
          { signal },
        );
        values = rows.flatMap((x) => (x.v ? [x.v] : []));
      } catch {
        values = undefined;
      }
    }
    if (
      signal.aborted ||
      scope !== writable ||
      checked !== revision ||
      !openResults.includes(r) ||
      ticket !== suggestion ||
      !sourceCurrent(scope.source)
    )
      return;
    const text = suggestFix(r, { prefixes, values, graph: scope.graph });
    if (!text) return;
    fix = {
      r,
      revision: checked,
      text,
      preview: null,
      edit: 0,
      unknown: false,
      busy: false,
      error: null,
      receipt: null,
    };
  }

  const placeholder = $derived(fix ? hasPlaceholder(fix.text) : false);
  const fixResolution = $derived(
    fix?.preview && source?.kind === 'guard' ? resolution(fix.r, fix.preview.report) : null,
  );
  const currentFix = $derived(
    !!writable &&
      !!fix &&
      !!revision &&
      sameRevision(fix.revision, revision) &&
      openResults.includes(fix.r),
  );
  const unchanged = $derived(
    !!fix?.preview && fix.preview.edit === fix.edit && fix.preview.text === fix.text,
  );
  const canRun = $derived(
    currentFix &&
      unchanged &&
      graphOfFix !== 'choose' &&
      !!fix?.preview?.canApply &&
      !fix.busy &&
      !fix.receipt &&
      !fix.unknown &&
      fix.preview.report.outcome === 'commit' &&
      fix.preview.report.wouldCommit,
  );

  async function preview() {
    const scope = writable;
    if (
      !scope ||
      !fix ||
      !currentFix ||
      placeholder ||
      fix.busy ||
      fix.receipt ||
      fix.unknown ||
      !sourceCurrent(scope.source)
    )
      return;
    const f = fix;
    const { text, edit } = f;
    f.preview = null;
    f.busy = true;
    f.error = null;
    try {
      const result = await previewUpdate(
        scope.target,
        text,
        f.revision,
        20,
        scope.controller.signal,
        scope.graph === 'choose' ? undefined : (scope.graph ?? 'default'),
        scope.source.kind === 'guard' && f.r.lang === 'shacl' ? f.r.focus : undefined,
      );
      if (
        scope === writable &&
        !scope.controller.signal.aborted &&
        f === fix &&
        currentFix &&
        sourceCurrent(scope.source)
      )
        f.preview = { ...result, text, edit };
    } catch (e) {
      if (f === fix && currentFix) f.error = api.errorMessage(e);
    } finally {
      f.busy = false;
    }
  }

  async function sendFix(action: 'apply' | 'query') {
    const scope = writable;
    if (
      !scope ||
      !fix ||
      !currentFix ||
      fix.busy ||
      fix.unknown ||
      fix.receipt ||
      (action === 'apply' && !canRun) ||
      !sourceCurrent(scope.source)
    )
      return;
    const f = fix;
    const { text, edit } = f;
    f.busy = true;
    f.error = null;
    // Consume approval before the final read, even if the read fails.
    if (action === 'apply') f.preview = null;
    // A refresh can replace the validation results while a write is in flight.
    // The same open fix still owns the reply after its approval expires.
    const owns = () =>
      !scope.controller.signal.aborted &&
      scope === writable &&
      f === fix &&
      sourceCurrent(scope.source);
    let dispatched = false;
    try {
      await confirmHead(scope.target, f.revision, scope.controller.signal);
      if (!owns() || !currentFix || f.edit !== edit || f.text !== text) return;
      if (action === 'query') {
        onopenquery?.(text);
        return;
      }
      if (scope.graph === 'choose') return;
      dispatched = true;
      const res = await applyUpdate(scope.target, text, f.revision, scope.graph ?? 'default');
      const receipt = await confirmedReceipt(scope.target, f.revision, res);
      if (!owns()) return;
      f.receipt = receipt;
      void run(scope.source, targets, '');
    } catch (e) {
      if (!owns()) return;
      f.preview = null;
      const refusal = e instanceof api.ApiError && e.body && !hasReceiptFields(e.body);
      if (!dispatched) {
        f.error = api.errorMessage(e);
      } else if (
        refusal &&
        ((e.status === 412 && e.code === 'precondition-failed') ||
          (e.status === 404 && e.code === 'no-such-branch'))
      ) {
        f.error = `The server refused the update to ${targetLabel}. Refresh Explore and review the current branch.`;
        void run(scope.source, targets, '');
      } else if (refusal && [400, 401, 403, 415, 422, 507].includes(e.status)) {
        f.error = api.errorMessage(e);
      } else {
        f.unknown = true;
        f.error = `Could not confirm the update receipt for ${targetLabel}. Check the branch history before making another change.`;
        void run(scope.source, targets, '');
      }
    } finally {
      f.busy = false;
    }
  }

  // --- keys: V opens the selected node's results, Shift+V selects the next node with one
  import { useKeymap } from '$lib/launcher.svelte';
  useKeymap([
    {
      id: 'validation.next',
      label: 'Select next node with validation results',
      active: () => !!withResults.length,
      run: () => {
        const i = withResults.findIndex((n) => n.id === selectedId);
        onselect?.(withResults[(i + 1) % withResults.length].id);
      },
    },
    {
      id: 'validation.open',
      label: 'Open selected validation results',
      active: () => !!selectedId && byNode.has(selectedId),
      run: () => {
        if (selectedId) open(selectedId);
      },
    },
  ]);

  // --- words ----------------------------------------------------------------------
  const short = (iri: string) => displayIri(iri, prefixes);
  const shapeName = (s: string) => (s.startsWith('_:') || s === 'START' ? s : short(s));
  const kindName = (r: VResult) => (r.lang === 'shacl' ? `sh:${r.kind}` : r.kind);
  const stateName = $derived(
    `${at ? `at ${at.replace(/^commit:/, 'commit ')}` : 'at the head'} on ${targetLabel}`,
  );
  const hasSparql = $derived(lang === 'shacl' && results.some((r) => r.kind === 'sparql'));
  const SOURCE_NAME: Record<SourceKind, string> = {
    guard: 'the write-time guard',
    graph: 'a shapes graph',
    editor: "the Validate panel's shapes",
  };
  const OUTCOME: Record<string, string> = {
    commit: 'The update would commit.',
    'no-change': 'The update would change nothing.',
    rejected: 'The write-time guard would reject the update.',
    'storage-refused': 'The storage limit would refuse the update.',
    'precondition-failed': 'A precondition would fail.',
  };
</script>

<svelte:window onstorage={editorChanged} />

{#if isLive}
  <section class="vo" aria-label="Validation overlay">
    {#if probe?.state === 'restricted' || probe?.state === 'unavailable'}
      <p class="faint small" role="status">{probe.message}.</p>
    {:else if probeError}
      <p class="danger small" role="alert">{probeError}</p>
    {:else if !probe}
      <p class="faint small"><span class="spinner"></span> Loading shapes…</p>
    {:else}
      <div class="vo-head">
        <span class="small">
          Validation with {SOURCE_NAME[sourceKind]}{sourceKind === 'graph' && graphIri
            ? ` ${short(graphIri)}`
            : ''}
        </span>
        <span class="spacer"></span>
        <span class="small faint" role="status" aria-live="polite">
          {#if paused}
            Paused while the history plays.
          {:else if validating && progress}
            <span class="spinner"></span> Validating {fmtInt(progress.done)} of {fmtInt(
              progress.total,
            )} nodes…
          {:else if !source}
            {sourceKind === 'graph'
              ? 'Choose a shapes graph in the Lenses menu.'
              : 'No shapes to validate with.'}
          {:else if validatedAt}
            {fmtInt(withResults.length)} of {fmtInt(validatedAt.nodes)} nodes have results, {stateName}.
          {/if}
        </span>
      </div>
      {#if error}<p class="danger small" role="alert">{error}</p>{/if}
      {#if targets.length >= MAX_DRAWN}
        <p class="faint small">
          Only the first {fmtInt(MAX_DRAWN)} nodes on the canvas are validated.
        </p>
      {/if}
      {#if hasSparql}
        <p class="faint small">
          Each node on the canvas is validated as a focus node. A SHACL-SPARQL constraint that looks
          beyond its focus node can give different results in a full validation.
        </p>
      {/if}
    {/if}
  </section>
{/if}

{#if openNode && isLive}
  <div
    class="vo-panel"
    bind:this={panel}
    role="dialog"
    aria-label="Validation results of {openNode.label}"
  >
    <div class="vo-panel-head">
      <h3 tabindex="-1">{openNode.label} · {countsText(openResults)}</h3>
      <button class="btn sm ghost icon" aria-label="Close the results" onclick={close}
        ><Icon name="x" size={13} /></button
      >
    </div>
    <p class="faint small">{lang === 'shex' ? 'ShEx' : 'SHACL'}, {stateName}.</p>
    {#if readOnly || at || paused}
      <p class="faint small">Return to a single branch at its head to preview and apply fixes.</p>
    {/if}
    {#each groupResults(openResults.slice(0, PANEL_LIMIT)) as g (g.shape + g.kind)}
      <section class="vo-group">
        <h4 class="small">{shapeName(g.shape)} · {kindName(g.results[0])}</h4>
        {#each g.results as r, i (i)}
          <div class="vo-result {r.severity}">
            <div class="small">
              <span class="sev">{MARK[r.severity]} {r.severity}</span>
              {#if r.path}· path <span class="mono">{short(r.path)}</span>{:else if r.pathText}·
                path
                <span class="mono">{r.pathText}</span>{/if}
              {#if r.value}· value <span class="mono">{displayTerm(r.value, prefixes)}</span
                >{:else if r.kind === 'minCount' || (r.kind === 'cardinality' && (r.count ?? 0) < (r.min ?? 0))}·
                no value{/if}
              {#if r.constraint}· <span class="mono">{r.constraint}</span>{/if}
            </div>
            {#if r.path || r.pathText || r.value}
              {@const isTooMany =
                !r.value &&
                (r.kind === 'maxCount' ||
                  (r.kind === 'cardinality' && r.max != null && (r.count ?? 0) > r.max))}
              {@const isMissing =
                !r.value &&
                (r.kind === 'minCount' ||
                  (r.kind === 'cardinality' && (r.count ?? 0) === 0 && (r.min ?? 0) > 0))}
              {@const underMinCount =
                !r.value &&
                r.kind === 'cardinality' &&
                (r.count ?? 0) > 0 &&
                (r.count ?? 0) < (r.min ?? 0)}
              <div class="vo-trace">
                <ValidationTraceStrip
                  focus={r.focus}
                  path={r.path ?? r.pathText ?? null}
                  value={r.value ??
                    (isTooMany
                      ? r.kind === 'cardinality' && r.count != null && r.max != null
                        ? `(too many: ${r.count}/${r.max})`
                        : '(too many)'
                      : underMinCount
                        ? `(${r.count} found, need ≥ ${r.min})`
                        : null)}
                  constraint={r.constraint ?? kindName(r)}
                  severity={r.severity}
                  missingValue={isMissing}
                  {prefixes}
                />
              </div>
            {/if}
            {#each r.messages as m, mi (mi)}<div class="small faint msg">{m}</div>{/each}
            <div class="row vo-actions">
              <button class="btn sm" onclick={() => showTriples(r)}>Show triples</button>
              {#if suggestFix(r, { prefixes })}
                <button
                  class="btn sm"
                  disabled={!writable || !revision}
                  onclick={() => void suggest(r)}>Suggest fix</button
                >
              {/if}
            </div>
          </div>
        {/each}
      </section>
    {/each}
    {#if openResults.length > PANEL_LIMIT}
      <p class="faint small">And {fmtInt(openResults.length - PANEL_LIMIT)} more results.</p>
    {/if}

    {#if fix && writable}
      <section class="vo-fix" aria-label="Suggested fix">
        <h4 class="small">Suggested fix</h4>
        <textarea
          class="mono"
          rows={Math.min(14, fix.text.split('\n').length + 1)}
          aria-label="Suggested update"
          readonly={fix.busy || !!fix.receipt || fix.unknown}
          oninput={() => {
            if (fix) fix.edit++;
          }}
          bind:value={fix.text}></textarea>
        {#if placeholder}
          <p class="faint small">Fill in placeholders such as ?value before you preview.</p>
        {/if}
        <div class="row vo-actions">
          <button
            class="btn sm primary"
            disabled={!currentFix || placeholder || fix.busy || !!fix.receipt || fix.unknown}
            onclick={preview}
          >
            {#if fix.busy}<span class="spinner"></span>{/if} Preview
          </button>
          <button class="btn sm" disabled={!canRun} onclick={() => void sendFix('apply')}
            >Apply to {targetLabel}</button
          >
          {#if onopenquery}
            <button
              class="btn sm ghost"
              disabled={fix.busy || !currentFix || !!fix.receipt || fix.unknown}
              onclick={() => void sendFix('query')}>Open in Query</button
            >
          {/if}
        </div>
        {#if !currentFix && !fix.receipt && !fix.error}
          <p class="faint small">
            Validation changed. Choose a current result to preview a new fix.
          </p>
        {/if}
        {#if fix.error}<p class="danger small" role="alert">{fix.error}</p>{/if}
        {#if fix.preview && currentFix}
          {@const p = fix.preview.report}
          <div class="small vo-preview" role="status">
            <p>Preview for {targetLabel} at commit {p.head}.</p>
            <p>{OUTCOME[p.outcome] ?? p.outcome}{p.error ? ` ${p.error}` : ''}</p>
            {#if graphOfFix === 'choose'}
              <p>Apply requires one known data graph.</p>
            {:else if p.outcome === 'commit' && !fix.preview.canApply}
              <p>
                This server does not advertise conditional Apply. Only the preview is available.
              </p>
            {/if}
            {#if p.commit?.inserted != null && p.wouldCommit}
              <p>{fmtInt(p.commit.inserted)} added, {fmtInt(p.commit.deleted)} removed.</p>
            {/if}
            {#if p.changes?.quads.length}
              <DiffLines
                quads={p.changes.quads}
                total={p.changes.total}
                label="Changes the update would make"
                maxHeight={180}
                ds={target}
              />
            {/if}
            <p class="resolution">
              {#if fixResolution === 'resolved'}
                The guard would resolve this result.
              {:else if fixResolution === 'remains'}
                The guard would still report this result.
              {:else}
                The preview cannot tell whether this resolves the result. The canvas is validated
                again after the update runs.
              {/if}
            </p>
            {#if !unchanged}<p class="faint">The text changed since the preview.</p>{/if}
          </div>
        {/if}
        {#if fix.receipt}
          <p class="ok small" role="status">
            {fix.receipt.committed ? 'Applied to' : 'No changes to'}
            {targetLabel} at commit {fix.receipt.commit.seq}.
          </p>
        {/if}
      </section>
    {/if}
  </div>
{/if}

<style>
  .vo {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border);
    background: var(--surface-2);
  }
  .vo-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .spacer {
    flex: 1;
  }
  .linkish {
    background: none;
    border: 0;
    padding: 0;
    color: var(--iri);
    cursor: pointer;
    font: inherit;
    text-align: left;
  }
  .vo-panel {
    position: absolute;
    right: 10px;
    top: 48px;
    max-height: calc(100% - 58px);
    width: min(340px, calc(100% - 20px));
    overflow: auto;
    z-index: 5;
    background: var(--surface);
    border: 1px solid var(--border-strong);
    border-radius: var(--r-lg);
    box-shadow: var(--shadow-pop);
    padding: 10px 12px;
  }
  .vo-panel-head {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .vo-panel-head h3 {
    flex: 1;
    margin: 0;
    font-size: var(--fs-md);
    overflow-wrap: anywhere;
  }
  .vo-group h4 {
    margin: 10px 0 4px;
  }
  .vo-result {
    border-left: 3px solid var(--danger);
    padding: 4px 8px;
    margin-bottom: 6px;
    background: var(--surface-2);
    border-radius: var(--r-sm);
    overflow-wrap: anywhere;
  }
  .vo-result.warning {
    border-left-color: var(--warn);
  }
  .vo-result.info {
    border-left-color: var(--text-3);
  }
  .sev {
    font-weight: 600;
  }
  .vo-trace {
    margin: var(--sp-1) 0;
  }
  .msg {
    margin-top: 2px;
  }
  .vo-actions {
    gap: 6px;
    margin-top: 4px;
    flex-wrap: wrap;
  }
  .vo-fix .btn {
    max-width: 100%;
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .vo-fix textarea {
    width: 100%;
    box-sizing: border-box;
    font-size: var(--fs-xs);
  }
  .danger {
    color: var(--danger);
  }
  .ok {
    color: var(--ok);
  }
  @media (max-width: 640px) {
    .vo-panel {
      position: fixed;
      left: 0;
      right: 0;
      top: auto;
      bottom: 0;
      width: auto;
      max-height: 70vh;
      border-radius: var(--r-lg) var(--r-lg) 0 0;
    }
  }
</style>
