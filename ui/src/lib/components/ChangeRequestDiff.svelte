<script lang="ts">
  // Inline diff of a change request (ROADMAP item 1659): reads the branch diff between the
  // release branch and the proposed source branch (or the recorded merge commit once merged)
  // and links every changed entity straight into the Ontology editor and Browse.
  import { untrack } from 'svelte';
  import { resolve } from '$app/paths';
  import * as api from '$lib/api';
  import { auth } from '$lib/auth.svelte';
  import type { ChangeRequest, Vocabulary } from '$lib/change-requests';
  import {
    CHANGE_REQUEST_DIFF_LIMIT,
    entityRevision,
    revisionPair,
    sameReview,
    diffQueryForRequest,
    extractChangedEntities,
    filterDiffQuads,
    isNamedGraphIri,
    normalizeDiffGraph,
    summarizeDiffGraphs,
  } from '$lib/change-requests-diff';
  import RevisionLinks from './RevisionLinks.svelte';
  import PagedRows from './PagedRows.svelte';
  import { MAIN, ntShort } from '$lib/branches';
  import { fmtInt } from '$lib/format';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import { routes } from '$lib/routes';

  let {
    ds,
    request,
    vocabulary = null,
    prefixes = {},
    onready,
  }: {
    ds: string;
    request: ChangeRequest;
    vocabulary?: Vocabulary | null;
    prefixes?: PrefixMap;
    onready?: (d: api.Diff | null) => void;
  } = $props();

  let diff = $state<api.Diff | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let query = $state('');
  let graphFilter = $state<string>('all');
  let vocabGraphsOnly = $state(false);
  let more = $state(false);
  let generation = 0;
  async function loadMore() {
    if (!diff || !spec || more) return;
    const mine = generation;
    more = true;
    try {
      const next = await api.diff(ds, {
        ...spec,
        ...revisionPair(diff),
        limit: Math.min(10000, allQuads.length + CHANGE_REQUEST_DIFF_LIMIT),
      });
      if (mine !== generation) return;
      if (!sameReview(diff, next) || !next.quads || next.quads.length <= allQuads.length)
        throw new Error('The pinned diff could not be extended. Refresh the review.');
      diff = next;
    } catch (e) {
      if (mine === generation) error = api.errorMessage(e);
    } finally {
      if (mine === generation) more = false;
    }
  }
  let reloadTick = $state(0);

  const spec = $derived(diffQueryForRequest(request, CHANGE_REQUEST_DIFF_LIMIT));
  const declaredGraphs = $derived(vocabulary?.graphs ?? []);

  $effect(() => {
    const currentDs = ds;
    const currentSpec = spec;
    void reloadTick;
    generation++;
    more = false;
    diff = null;
    error = null;
    loading = false;
    query = '';
    graphFilter = 'all';
    // each confirmed caller reads the diff, and what one read is not the next one's
    if (!currentDs || !currentSpec || auth.reader === null) return;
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
    return () => {
      generation++;
      ctl.abort();
    };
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

  $effect(() => {
    onready?.(
      diff && !error && !loading && !more && !truncated && filteredQuads.length === totalChanges
        ? diff
        : null,
    );
  });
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

    {#if spec.fromBranch && spec.toBranch}
      <div class="diff-head">
        Base <RevisionLinks {ds} branch={spec.fromBranch} seq={diff.from.commit.seq} />
        Target <RevisionLinks {ds} branch={spec.toBranch} seq={diff.to.commit.seq} />
      </div>
    {/if}
    {#if truncated}
      <p class="muted">
        Showing the first {fmtInt(allQuads.length)} of {fmtInt(totalChanges)} changed quads.
        {#if allQuads.length < 10000}<button class="btn sm" disabled={more} onclick={loadMore}
            >Load more changes</button
          >{/if}
      </p>
    {/if}

    {#if filteredQuads.length < totalChanges}
      <p>
        {fmtInt(filteredQuads.length)} matching, {fmtInt(allQuads.length - filteredQuads.length)} hidden
        by filters, {fmtInt(totalChanges - allQuads.length)} unseen. Load all changes and clear restrictive
        filters before approval.
      </p>
    {/if}
    {#if totalChanges > 10000 && truncated}
      <p>This review exceeds the inline limit of 10,000 changes. Approval is unavailable here.</p>
    {/if}
    {#if totalChanges === 0}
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
          <PagedRows rows={entities} size={50} label="Changed entities pages"
            >{#snippet children(visible)}
              <ul class="entity-list">
                {#each visible as entity (entity.iri)}
                  {@const revision = entityRevision(request, diff!, entity)}
                  {@const br = branchParamForLink(revision.branch)}
                  {@const gr = revision.graph}
                  <li>
                    <a
                      class="entity-link"
                      href={routes.ontology(ds, { branch: br, graph: gr, iri: entity.iri })}
                      title="Open {entity.iri} in the Ontology editor at the live branch head"
                    >
                      {displayIri(entity.iri, prefixes)}
                    </a>
                    <span class="counts">
                      {#if entity.added > 0}<span class="add">+{entity.added}</span>{/if}
                      {#if entity.removed > 0}<span class="del">−{entity.removed}</span>{/if}
                    </span>
                    <a
                      class="browse-link"
                      href={routes.browse(ds, {
                        branch: br,
                        graph: gr,
                        iri: entity.iri,
                        at: revision.at,
                      })}
                      title="Open {entity.iri} in Browse"
                    >
                      Browse
                    </a>
                  </li>
                {/each}
              </ul>
            {/snippet}</PagedRows
          >
        {/if}
      </div>

      <details class="quads-details" open={filteredQuads.length <= 40}>
        <summary>Changed triples ({fmtInt(filteredQuads.length)})</summary>
        {#if filteredQuads.length === 0}
          <p class="muted">No changed triples match the current filter.</p>
        {:else}
          <PagedRows rows={filteredQuads} size={100} label="Changed triples pages"
            >{#snippet children(visible)}
              <ul class="quad-list">
                {#each visible as q, i (`${q.op}:${q.subject}:${q.predicate}:${q.object}:${q.graph ?? ''}:${i}`)}
                  <li class:quad-add={q.op === '+'} class:quad-del={q.op === '-'}>
                    <span class="op" role="img" aria-label={q.op === '+' ? 'Added' : 'Removed'}
                      >{q.op}</span
                    >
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
              </ul>{/snippet}</PagedRows
          >
        {/if}
      </details>
    {/if}
  {/if}
</section>

<style>
  .cr-diff {
    display: grid;
    gap: var(--sp-2-5);
    padding-top: var(--sp-3);
    border-top: 1px solid var(--border);
  }
  .diff-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2-5);
  }
  .diff-head h3,
  .entities h4 {
    margin: 0;
    font-size: var(--fs-md);
  }
  .diff-link {
    margin-left: auto;
    font-size: var(--fs);
    color: var(--iri);
  }
  .diff-summary {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--sp-2);
    margin: 0;
    font-size: var(--fs-md);
  }
  .add {
    color: var(--added);
    font-weight: 600;
  }
  .del {
    color: var(--removed);
    font-weight: 600;
  }
  .muted {
    color: var(--text-2);
    margin: 0;
    font-size: var(--fs);
  }
  .error-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  .error {
    color: var(--danger);
    margin: 0;
  }
  .diff-filters {
    display: flex;
    flex-wrap: wrap;
    align-items: end;
    gap: var(--sp-2-5);
  }
  .filter-field {
    display: grid;
    gap: var(--sp-1);
    font-size: var(--fs);
  }
  .check-field {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-1-5);
    font-size: var(--fs);
  }
  .entity-list {
    list-style: none;
    margin: var(--sp-1-5) 0 0;
    padding: 0;
    display: grid;
    gap: var(--sp-1);
  }
  .entity-list li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
    font-size: var(--fs-md);
  }
  .entity-link {
    color: var(--iri);
    font-family: var(--font-mono);
    text-decoration: none;
    overflow-wrap: anywhere;
  }
  .entity-link:hover {
    text-decoration: underline;
  }
  .browse-link {
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  .counts {
    display: inline-flex;
    gap: var(--sp-1-5);
    font-size: var(--fs-sm);
  }
  .quads-details summary {
    cursor: pointer;
    font-size: var(--fs-md);
    font-weight: 500;
  }
  .quad-list {
    list-style: none;
    margin: var(--sp-1-5) 0 0;
    padding: 0;
    display: grid;
    gap: var(--sp-half);
    font-size: var(--fs);
  }
  .quad-list li {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--sp-1-5);
    padding: var(--sp-half) var(--sp-1-5);
    border-radius: var(--r-sm);
    overflow-wrap: anywhere;
  }
  .quad-add {
    background: var(--added-soft);
  }
  .quad-del {
    background: var(--removed-soft);
  }
  .op {
    font-family: var(--font-mono);
    font-weight: 700;
    flex: none;
  }
  .triple {
    font-family: var(--font-mono);
    overflow-wrap: anywhere;
  }
  .graph-tag {
    color: var(--text-2);
    font-size: var(--fs-sm);
  }
</style>
