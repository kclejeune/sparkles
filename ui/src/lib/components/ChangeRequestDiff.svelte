<script lang="ts">
  // Inline diff of a change request (ROADMAP item 1659): reads the branch diff between the
  // release branch and the proposed source branch (or the recorded merge commit once merged)
  // and links every changed entity straight into the Ontology editor and Browse.
  import { untrack } from 'svelte';
  import { resolve } from '$app/paths';
  import * as api from '$lib/api';
  import type { ChangeRequest, Vocabulary } from '$lib/change-requests';
  import {
    CHANGE_REQUEST_DIFF_LIMIT,
    diffQueryForRequest,
    extractChangedEntities,
    filterDiffQuads,
    isNamedGraphIri,
    normalizeDiffGraph,
    summarizeDiffGraphs,
  } from '$lib/change-requests-diff';
  import { MAIN, ntShort } from '$lib/branches';
  import { fmtInt } from '$lib/format';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import { routes } from '$lib/routes';

  let {
    ds,
    request,
    vocabulary = null,
    prefixes = {},
  }: {
    ds: string;
    request: ChangeRequest;
    vocabulary?: Vocabulary | null;
    prefixes?: PrefixMap;
  } = $props();

  let diff = $state<api.Diff | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let query = $state('');
  let graphFilter = $state<string>('all');
  let vocabGraphsOnly = $state(false);
  let reloadTick = $state(0);

  const spec = $derived(diffQueryForRequest(request, CHANGE_REQUEST_DIFF_LIMIT));
  const declaredGraphs = $derived(vocabulary?.graphs ?? []);

  $effect(() => {
    const currentDs = ds;
    const currentSpec = spec;
    void reloadTick;
    diff = null;
    error = null;
    loading = false;
    query = '';
    graphFilter = 'all';
    if (!currentDs || !currentSpec) return;
    const ctl = new AbortController();
    loading = true;
    untrack(() => {
      void api
        .diff(currentDs, {
          fromBranch: currentSpec.fromBranch,
          toBranch: currentSpec.toBranch,
          from: currentSpec.from,
          to: currentSpec.to,
          quads: true,
          limit: currentSpec.limit,
          signal: ctl.signal,
        })
        .then((res) => {
          if (ctl.signal.aborted) return;
          diff = res;
        })
        .catch((err) => {
          if (ctl.signal.aborted) return;
          error = api.errorMessage(err);
        })
        .finally(() => {
          if (!ctl.signal.aborted) loading = false;
        });
    });
    return () => ctl.abort();
  });

  const allQuads = $derived(diff?.quads ?? []);
  const graphSummaries = $derived(summarizeDiffGraphs(allQuads));
  const selectedGraph = $derived<string | null | 'all'>(
    graphFilter === 'all' ? 'all' : graphFilter === 'default' ? null : graphFilter,
  );
  const activeVocabGraphs = $derived(
    vocabGraphsOnly && declaredGraphs.length > 0 ? declaredGraphs : null,
  );
  const filteredQuads = $derived(
    filterDiffQuads(allQuads, {
      graph: selectedGraph,
      graphs: activeVocabGraphs,
      query,
    }),
  );
  const entities = $derived(extractChangedEntities(filteredQuads));
  const totalChanges = $derived((diff?.added ?? 0) + (diff?.removed ?? 0));
  const truncated = $derived(diff != null && totalChanges > allQuads.length);

  function entityGraph(graphs: (string | null)[]): string | null {
    return graphs.find((g) => isNamedGraphIri(g)) ?? null;
  }

  function formatGraphLabel(graph: string | null): string {
    const norm = normalizeDiffGraph(graph);
    if (!norm) return 'default graph';
    return isNamedGraphIri(norm) ? displayIri(norm, prefixes) : norm;
  }

  function branchParamForLink(branch: string | null): string | null {
    return branch && branch !== MAIN ? branch : null;
  }
</script>

<section class="cr-diff" aria-label="Proposed changes" aria-live="polite">
  <div class="diff-head">
    <h3>Changes</h3>
    {#if spec}
      <button type="button" class="btn sm ghost" disabled={loading} onclick={() => reloadTick++}>
        Refresh diff
      </button>
    {/if}
    {#if request.target && !request.sourceGone && request.status !== 'merged'}
      <a
        class="diff-link"
        href="{resolve('/datasets/[name]/merge', { name: ds })}?source={encodeURIComponent(
          request.source,
        )}&target={encodeURIComponent(request.target)}"
      >
        Open merge preview
      </a>
    {/if}
  </div>

  {#if !spec}
    <p class="muted">
      {#if request.unreadable}
        The branch diff is unavailable because one of the branches cannot be read.
      {:else if request.status === 'merged'}
        The merged commit was not recorded for this request, so its historical diff is unavailable.
      {:else if request.sourceGone}
        The source branch no longer exists, so its diff cannot be read.
      {:else}
        No diff is available for this request.
      {/if}
    </p>
  {:else if loading}
    <p class="muted">Reading diff…</p>
  {:else if error}
    <div class="error-row" role="alert">
      <p class="error">Could not read branch diff: {error}</p>
      <button type="button" class="btn sm ghost" onclick={() => reloadTick++}>Retry</button>
    </div>
  {:else if diff}
    <p class="diff-summary" role="status">
      <span class="add">+{fmtInt(diff.added)}</span>
      <span class="del">−{fmtInt(diff.removed)}</span>
      <span class="muted">
        {diff.added + diff.removed === 1 ? 'quad' : 'quads'}
        {#if spec.mode === 'mergedCommit'}
          in merge commit {request.mergedCommit} on {request.target}
        {:else}
          between {request.target} (commit {diff.from.commit.seq}) and {request.source} (commit {diff
            .to.commit.seq})
        {/if}
      </span>
    </p>

    {#if truncated}
      <p class="muted">
        Showing the first {fmtInt(allQuads.length)} of {fmtInt(totalChanges)} changed quads.
      </p>
    {/if}

    {#if allQuads.length === 0}
      <p class="muted">No triple differences between these revisions.</p>
    {:else}
      <div class="diff-filters">
        <label class="filter-field">
          <span>Filter changes</span>
          <input
            type="search"
            class="input sm"
            placeholder="Filter entities or triples…"
            aria-label="Filter changed entities and triples"
            bind:value={query}
          />
        </label>
        {#if graphSummaries.length > 1}
          <label class="filter-field">
            <span>Graph</span>
            <select class="select sm" aria-label="Filter diff by graph" bind:value={graphFilter}>
              <option value="all">All graphs ({graphSummaries.length})</option>
              {#each graphSummaries as g (g.graph ?? 'default')}
                <option value={g.graph ?? 'default'}>
                  {formatGraphLabel(g.graph)} (+{g.added} / −{g.removed})
                </option>
              {/each}
            </select>
          </label>
        {/if}
        {#if declaredGraphs.length > 0}
          <label class="check-field">
            <input type="checkbox" bind:checked={vocabGraphsOnly} />
            Vocabulary graphs only
          </label>
        {/if}
      </div>

      <div class="entities" aria-label="Changed entities">
        <h4>Changed entities ({fmtInt(entities.length)})</h4>
        {#if entities.length === 0}
          <p class="muted">No named entities match the current filter.</p>
        {:else}
          <ul class="entity-list">
            {#each entities.slice(0, 50) as entity (entity.iri)}
              {@const br = branchParamForLink(spec.editorBranch)}
              {@const gr = entityGraph(entity.graphs)}
              <li>
                <a
                  class="entity-link"
                  href={routes.ontology(ds, { branch: br, graph: gr, iri: entity.iri })}
                  title="Open {entity.iri} in the Ontology editor"
                >
                  {displayIri(entity.iri, prefixes)}
                </a>
                <span class="counts">
                  {#if entity.added > 0}<span class="add">+{entity.added}</span>{/if}
                  {#if entity.removed > 0}<span class="del">−{entity.removed}</span>{/if}
                </span>
                <a
                  class="browse-link"
                  href={routes.browse(ds, { branch: br, graph: gr, iri: entity.iri })}
                  title="Open {entity.iri} in Browse"
                >
                  Browse
                </a>
              </li>
            {/each}
          </ul>
          {#if entities.length > 50}
            <p class="muted">Showing the first 50 of {fmtInt(entities.length)} changed entities.</p>
          {/if}
        {/if}
      </div>

      <details class="quads-details" open={filteredQuads.length <= 40}>
        <summary>Changed triples ({fmtInt(filteredQuads.length)})</summary>
        {#if filteredQuads.length === 0}
          <p class="muted">No changed triples match the current filter.</p>
        {:else}
          <ul class="quad-list">
            {#each filteredQuads as q, i (`${q.op}:${q.subject}:${q.predicate}:${q.object}:${q.graph ?? ''}:${i}`)}
              <li class:quad-add={q.op === '+'} class:quad-del={q.op === '-'}>
                <span class="op" aria-label={q.op === '+' ? 'Added' : 'Removed'}>{q.op}</span>
                <code class="triple">
                  {ntShort(q.subject, prefixes)}
                  {ntShort(q.predicate, prefixes)}
                  {ntShort(q.object, prefixes)}
                </code>
                {#if q.graph}
                  {@const normGraph = normalizeDiffGraph(q.graph)}
                  <span class="graph-tag" title={normGraph ?? q.graph}
                    >in {formatGraphLabel(q.graph)}</span
                  >
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </details>
    {/if}
  {/if}
</section>

<style>
  .cr-diff {
    display: grid;
    gap: 0.6rem;
    padding-top: 0.75rem;
    border-top: 1px solid var(--border, #ddd);
  }
  .diff-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.6rem;
  }
  .diff-head h3,
  .entities h4 {
    margin: 0;
    font-size: 0.95rem;
  }
  .diff-link {
    margin-left: auto;
    font-size: 0.85rem;
    color: var(--iri, var(--link, inherit));
  }
  .diff-summary {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 0.45rem;
    margin: 0;
    font-size: 0.9rem;
  }
  .add {
    color: var(--ok, #1a7f37);
    font-weight: 600;
  }
  .del {
    color: var(--danger, #c33);
    font-weight: 600;
  }
  .muted {
    color: var(--muted, var(--text-2, #888));
    margin: 0;
    font-size: 0.85rem;
  }
  .error-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
  }
  .error {
    color: var(--danger, #c33);
    margin: 0;
  }
  .diff-filters {
    display: flex;
    flex-wrap: wrap;
    align-items: end;
    gap: 0.6rem;
  }
  .filter-field {
    display: grid;
    gap: 0.2rem;
    font-size: 0.8rem;
  }
  .check-field {
    display: inline-flex;
    align-items: center;
    gap: 0.35rem;
    font-size: 0.8rem;
  }
  .entity-list {
    list-style: none;
    margin: 0.35rem 0 0;
    padding: 0;
    display: grid;
    gap: 0.25rem;
  }
  .entity-list li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5rem;
    font-size: 0.88rem;
  }
  .entity-link {
    color: var(--iri, var(--link, inherit));
    font-family: var(--font-mono, monospace);
    text-decoration: none;
    overflow-wrap: anywhere;
  }
  .entity-link:hover {
    text-decoration: underline;
  }
  .browse-link {
    font-size: 0.78rem;
    color: var(--text-2, #666);
  }
  .counts {
    display: inline-flex;
    gap: 0.35rem;
    font-size: 0.78rem;
  }
  .quads-details summary {
    cursor: pointer;
    font-size: 0.88rem;
    font-weight: 500;
  }
  .quad-list {
    list-style: none;
    margin: 0.4rem 0 0;
    padding: 0;
    display: grid;
    gap: 2px;
    font-size: 0.8rem;
  }
  .quad-list li {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 0.4rem;
    padding: 2px 6px;
    border-radius: 4px;
    overflow-wrap: anywhere;
  }
  .quad-add {
    background: color-mix(in srgb, var(--ok, #2a7) 10%, transparent);
  }
  .quad-del {
    background: color-mix(in srgb, var(--danger, #c33) 10%, transparent);
  }
  .op {
    font-family: var(--font-mono, monospace);
    font-weight: 700;
    flex: none;
  }
  .triple {
    font-family: var(--font-mono, monospace);
    overflow-wrap: anywhere;
  }
  .graph-tag {
    color: var(--text-2, #888);
    font-size: 0.75rem;
  }
</style>
