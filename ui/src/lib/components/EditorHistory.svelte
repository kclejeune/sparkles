<script lang="ts">
  // A Workbench editor's History tab (ROADMAP item 633), in the manner of WebProtégé's
  // Changes: the branch's commits newest first, each opening to what it changed as a change
  // set, with a link to the commit's full diff.
  import * as api from '$lib/api';
  import { changeNamesQuery, parseChangeNames } from '$lib/browse';
  import { changeIris } from '$lib/changeset';
  import { fmtDelta } from '$lib/commits';
  import type { PrefixMap } from '$lib/rdf';
  import { LatestRun } from '$lib/supersede';
  import ChangeSet from './ChangeSet.svelte';
  import CommitHistoryList from './CommitHistoryList.svelte';

  let {
    name,
    target,
    branch = null,
    graph = null,
    langs = [],
    prefixes = {},
    onopen,
    refreshKey = 0,
  }: {
    /** The dataset. */
    name: string;
    /** The dataset on its branch (`ds@branch`), as the API takes it. */
    target: string;
    branch?: string | null;
    /** The graph the editor shows; a commit's changes are read for it alone. */
    graph?: string | null;
    /** The caller's languages, best first, for the labels of the changes. */
    langs?: readonly string[];
    prefixes?: PrefixMap;
    /** Opens an entity in the editor. */
    onopen?: (iri: string) => void;
    /** Bump to reload the newest commits (after a write). */
    refreshKey?: number;
  } = $props();

  const PAGE = 25;
  /** Changes a commit lists at most; the full diff has the rest. */
  const CHANGES = 300;

  let commits = $state<api.Commit[]>([]);
  let next = $state<number | null>(null);
  let loading = $state(false);
  let error = $state<Error | null>(null);
  let open = $state<number | null>(null);
  let diffs = $state<Record<number, api.Diff | Error>>({});
  const runs = new LatestRun();
  let now = $state(Date.now());

  async function load(before?: number) {
    const owns = runs.claim('page');
    loading = true;
    try {
      const p = await api.commits(target, { limit: PAGE, before });
      if (!owns()) return;
      commits = before == null ? p.commits : [...commits, ...p.commits];
      const last = p.commits.at(-1);
      next = p.next && last ? last.seq : null;
      error = null;
      now = Date.now();
    } catch (e) {
      if (owns()) error = e as Error;
    } finally {
      if (owns()) loading = false;
    }
  }

  $effect(() => {
    void refreshKey;
    void target;
    diffs = {};
    open = null;
    names = new Map();
    asked.clear();
    void load();
  });

  async function toggle(c: api.Commit) {
    if (open === c.seq) {
      open = null;
      return;
    }
    open = c.seq;
    // opening a commit again reads its changes again after a failed read
    if (diffs[c.seq] && !(diffs[c.seq] instanceof Error)) return;
    delete diffs[c.seq];
    const owns = runs.claim(`diff:${c.seq}`);
    try {
      const d = await api.diff(target, {
        from: String(Math.max(c.seq - 1, 0)),
        to: String(c.seq),
        quads: true,
        limit: CHANGES,
        // no graph means every graph to the route, and the editor shows the default graph
        graph: graph ?? 'default',
      });
      if (!owns()) return;
      diffs = { ...diffs, [c.seq]: d };
      void loadNames(changeIris(d.quads ?? []));
    } catch (e) {
      if (owns()) diffs = { ...diffs, [c.seq]: e as Error };
    }
  }

  /** The labels of the IRIs the opened changes name, read once each. */
  let names = $state<Map<string, string>>(new Map());
  const asked = new Set<string>();
  async function loadNames(iris: string[]) {
    const todo = iris.filter((i) => !asked.has(i) && /^https?:|^urn:/.test(i)).slice(0, 300);
    if (!todo.length) return;
    for (const i of todo) asked.add(i);
    try {
      const rows = await api.select(target, changeNamesQuery(todo, graph));
      names = new Map([...names, ...parseChangeNames(rows as never, langs)]);
    } catch {
      // the changes keep their short forms
    }
  }
  const label = (iri: string) => names.get(iri) ?? null;
</script>

<CommitHistoryList
  {name}
  {branch}
  {commits}
  {open}
  {loading}
  {error}
  hasMore={next != null}
  {now}
  className="history"
  listLabel="Changes"
  emptyText="No commits yet."
  loadingText="Reading commits…"
  ontoggle={toggle}
  onmore={() => load(next!)}
>
  {#snippet meta(c)}
    {#if c.inserted != null}<span class="faint small mono">{fmtDelta(c)}</span>{/if}
  {/snippet}
  {#snippet body(c)}
    {@const d = diffs[c.seq]}
    {#if !d}<p class="faint small"><span class="spinner"></span> Reading the changes…</p>
    {:else if d instanceof Error}<p class="error-box" role="alert">
        {api.errorMessage(d)}
      </p>
    {:else}
      {#if !d.quads?.length}<p class="faint small">
          {graph ? 'Nothing changed in this graph.' : 'Nothing changed.'}
        </p>{/if}
      <ChangeSet
        quads={d.quads ?? []}
        total={d.added + d.removed}
        name={label}
        {prefixes}
        {onopen}
        label="Changes of commit {c.seq}"
      />
    {/if}
  {/snippet}
</CommitHistoryList>

<style>
  .small {
    font-size: var(--fs-sm);
  }
</style>
