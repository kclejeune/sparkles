<script lang="ts">
  // The provenance chain of a cited sentence as five steps: the sentence, the claims or
  // triples behind it, the passage or document of the chosen claim, its source, and the
  // commit it was read at. Each step says what is missing instead of leaving it out. The
  // dialog gives the focus back to the sentence that opened it.
  import { tick, untrack } from 'svelte';
  import { resolve } from '$app/paths';
  import { errorMessage, type Term } from '$lib/api';
  import { MAIN, onBranch } from '$lib/branches';
  import { CitationTrace } from '$lib/citation-trace.svelte';
  import { commitOf, MAX_ROW_CLAIMS, type CitationRequest, type Claim } from '$lib/citations';
  import { diffGraphHref } from '$lib/diff-graph';
  import { resourceParams } from '$lib/explore-scope';
  import { shortLabel } from '$lib/graph';
  import { reportHref, statusClass, type ReportStatus } from '$lib/graphrag';
  import { confidence, principalName } from '$lib/memory';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import { readFailure } from '$lib/read-state.svelte';
  import HitAttribution from './HitAttribution.svelte';
  import Modal from './Modal.svelte';
  import ReadNotice from './ReadNotice.svelte';
  import RevisionLinks from './RevisionLinks.svelte';
  import TermView from './TermView.svelte';

  let {
    request,
    prefixes,
    onclose,
  }: {
    /** The sentence to trace, or null when closed. */
    request: CitationRequest | null;
    prefixes: PrefixMap;
    onclose: () => void;
  } = $props();

  const uid = $props.id();
  const trace = new CitationTrace();
  let picked = $state<string | null>(null);

  $effect(() => {
    const r = request;
    untrack(() => {
      picked = null;
      if (r) trace.open(r);
      else trace.close();
    });
    return () => trace.close();
  });

  const shown = $derived(trace.claims.slice(0, MAX_ROW_CLAIMS));
  // the choice survives the evidence that lands later, and falls back to the first claim
  const claim = $derived<Claim | null>(shown.find((c) => c.key === picked) ?? shown[0] ?? null);
  const report = $derived(trace.reports.find((r) => r.iri === claim?.report) ?? null);
  const target = $derived(request ? onBranch(request.ds, request.branch) : '');
  const loading = $derived(
    trace.evidence.phase === 'loading' || trace.reportRead.phase === 'loading',
  );
  /**
   * The evidence read of the chosen claim. Each report's facts are read on their own, so the
   * failure of one says nothing about the facts of another.
   */
  const evidence = $derived(
    claim?.lookup === 'failed' && request
      ? { phase: readFailure(claim.error, request.ds), error: claim.error }
      : claim?.lookup
        ? { phase: 'ready' as const, error: null }
        : trace.evidence,
  );
  /** The commit the chosen claim was read at: its report's, or the answer's. */
  const commit = $derived(report ? (report.builtFrom ?? null) : trace.readAt);
  /** The state links open: the claim's commit, else what the answer named. */
  const at = $derived(commit != null ? `commit:${commit}` : report ? undefined : request?.at);
  const fresh = $derived(report ? trace.reportFreshness(report) : trace.freshness);
  const exact = $derived(trace.claims.some((c) => c.role === 'row'));
  const direct = $derived(trace.claims.some((c) => c.role === 'cited'));
  const context = $derived(trace.claims.some((c) => c.role === 'context'));
  const quotes = $derived([
    ...new Set((claim?.evidence ?? []).flatMap((c) => (c.quote ? [c.quote] : []))),
  ]);
  const documents = $derived([
    ...new Set((claim?.evidence ?? []).flatMap((c) => (c.source ? [c.source] : []))),
  ]);

  /** Close the dialog of `r`. Its `close` event can arrive after another sentence opened. */
  function close(r: CitationRequest) {
    if (request !== r) return;
    const opener = r.opener;
    onclose();
    // the browser restores the focus itself, except to a control it did not focus on click
    void tick().then(() => {
      if (opener?.isConnected) opener.focus({ preventScroll: true });
    });
  }

  /** A link that leaves this page closes the dialog, which would cover the next one. */
  function leave(e: MouseEvent) {
    const a = (e.target as Element).closest('a');
    if (!a || a.target || e.button || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    onclose();
  }

  // recall samples the facts around an entity, so one it leaves out may still have a source
  const UNSAMPLED =
    'This fact is not among those that were read around its entity. It may still have a source.';

  const exploreHref = (iri: string) =>
    `${resolve('/explore')}?${resourceParams(target, iri, undefined, at)}`;
  const graphName = (g: string) =>
    g === 'default' ? 'the default graph' : g.replace(/^<(.*)>$/, '$1');
  const label = (t: Term) =>
    t.type === 'uri'
      ? shortLabel(t.value, prefixes)
      : t.type === 'triple'
        ? 'a triple'
        : String(t.value);
</script>

{#snippet entity(t: Term)}
  {#if t.type === 'uri'}<a class="t-iri" href={exploreHref(t.value)} title={t.value}>{label(t)}</a
    >{:else}<TermView term={t} {prefixes} />{/if}
{/snippet}

<!-- a request has a dialog of its own, so the late close of one leaves the next one open -->
{#each request ? [request] : [] as own (own)}
  <Modal open title="Where this comes from" width={760} onclose={() => close(own)}>
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="trace" data-testid="citation-chain" data-phase={trace.phase} onclick={leave}>
      <ol class="chain" aria-label="Provenance chain">
        <li>
          <h3>{own.what === 'finding' ? 'Report finding' : 'Answer sentence'}</h3>
          <blockquote>{own.sentence}</blockquote>
          {#each own.rows as r (r.n)}
            <p class="small">
              <span class="faint">Row {r.n}</span>
              {#each r.cells as c, i (i)}
                <span class="cell"
                  ><span class="faint">{c.name}</span> {@render entity(c.term)}</span
                >
              {/each}
            </p>
          {/each}
          {#each own.points as p (p.n)}
            <p class="small"><span class="faint">Point {p.n}</span> {p.text}</p>
          {/each}
        </li>

        <li>
          <h3>Claim or triple</h3>
          {#if own.note}
            <p class="muted" data-testid="citation-note">{own.note}</p>
          {:else}
            {#if trace.reportRead.phase !== 'ready'}
              <ReadNotice
                phase={trace.reportRead.phase}
                what="the community reports"
                error={trace.reportRead.error}
                unsupported="This server has no community reports."
                onretry={() => trace.retry()}
              />
            {/if}
            {#if shown.length}
              <fieldset>
                <legend class="small faint">
                  {#if own.rows.length}
                    {exact
                      ? "Facts that state the row's values come first."
                      : "None of the facts that were read states the row's values directly. These are about its entities."}
                  {:else if own.what === 'finding'}Facts the finding cites.
                  {:else if !context}Facts the findings behind this sentence cite.
                  {:else if direct}Facts the findings behind this sentence cite come first. Those
                    marked context are from reports it used without naming a finding.
                  {:else}The answer names no finding for this sentence, so the facts it rests on are
                    not recorded. These are context from the reports it used.{/if}
                </legend>
                {#each shown as c (c.key)}
                  <label class="claim" class:on={claim?.key === c.key}>
                    <input
                      type="radio"
                      name="{uid}-claim"
                      value={c.key}
                      checked={claim?.key === c.key}
                      onchange={() => (picked = c.key)}
                    />
                    <span>
                      {#if c.triple}
                        {label(c.triple.s)}
                        <span class="faint">{label(c.triple.p)}</span>
                        {label(c.triple.o)}
                      {:else}<span class="mono">{displayIri(c.ref ?? '', prefixes)}</span>{/if}
                      {#if c.role === 'row'}<span class="badge">in the row</span>
                      {:else if c.role === 'context'}<span class="badge">context</span>{/if}
                    </span>
                  </label>
                {/each}
              </fieldset>
              {#if trace.claims.length > shown.length}
                <p class="small faint">
                  The first {shown.length} of {trace.claims.length} facts.
                </p>
              {/if}
              {#if claim?.finding && own.what === 'answer'}
                <p class="small">
                  <span class="faint"
                    >{claim.role === 'context' ? 'Finding in the report' : 'Finding'}</span
                  >
                  {claim.finding}
                </p>
              {/if}
              {#if claim?.triple}
                <p class="small jumps">
                  <span class="faint">Open</span>
                  {@render entity(claim.triple.s)}
                  {#if claim.triple.o.type === 'uri'}{@render entity(claim.triple.o)}{/if}
                  <span class="faint">in Explore</span>
                </p>
              {/if}
            {:else if !loading && trace.evidence.phase === 'ready'}
              <p class="muted">
                {own.rows.length
                  ? trace.truncated
                    ? "The part of the graph that was read has no facts about the row's entities."
                    : "No recorded facts about the row's entities were found."
                  : 'No cited facts are recorded for this sentence.'}
              </p>
            {:else if !loading}
              <p class="muted">The facts behind this sentence could not be read.</p>
            {/if}
          {/if}
        </li>

        <li>
          <h3>Passage or document</h3>
          {#if own.note}
            <p class="muted">Not available without the cited facts.</p>
          {:else if evidence.phase !== 'ready'}
            <ReadNotice
              phase={evidence.phase}
              what="the evidence"
              error={evidence.error}
              unsupported={evidence.error instanceof Error && own.branch && own.branch !== MAIN
                ? errorMessage(evidence.error)
                : 'This server cannot recall the evidence of a fact.'}
              onretry={() => trace.retry()}
            />
          {:else if quotes.length || documents.length}
            {#each quotes as q (q)}<blockquote>{q}</blockquote>{/each}
            {#each documents as url (url)}
              <p class="small">
                <span class="faint">Document</span>
                {#if /^https?:\/\//.test(url)}<a
                    href={url}
                    target="_blank"
                    rel="noopener noreferrer">{url}</a
                  >{:else}<span class="mono">{url}</span>{/if}
              </p>
            {/each}
          {:else}
            <p class="muted">
              {!claim
                ? 'There is no fact to find a passage for.'
                : claim.lookup === 'read'
                  ? 'No passage or document is recorded for this fact.'
                  : UNSAMPLED}
            </p>
          {/if}
        </li>

        <li>
          <h3>Source</h3>
          {#if report}
            <p>
              <span class="faint">Report</span>
              {#if report.community}<a
                  href={reportHref(resolve('/datasets/[name]', { name: own.ds }), report.community)}
                  >{report.title}</a
                >{:else}{report.title}{/if}
              {#if report.status}<span class="badge {statusClass(report.status as ReportStatus)}"
                  >{report.status}</span
                >{/if}
              {#if report.replaced}<span class="muted">A later build or review replaced it.</span
                >{/if}
            </p>
          {/if}
          {#each claim?.evidence ?? [] as c, i (i)}
            <dl class="source">
              <div>
                <dt>Graph</dt>
                <dd class="mono">{graphName(c.graph)}</dd>
              </div>
              {#if c.by}<div>
                  <dt>Stated by</dt>
                  <dd>{principalName(c.by)}</dd>
                </div>{/if}
              {#if c.recordedBy}<div>
                  <dt>Recorded by</dt>
                  <dd>{principalName(c.recordedBy)}</dd>
                </div>{/if}
              {#if c.at}<div>
                  <dt>Recorded</dt>
                  <dd>{c.at}</dd>
                </div>{/if}
              {#if c.confidence != null}<div>
                  <dt>Confidence</dt>
                  <dd>{confidence(c.confidence)}</dd>
                </div>{/if}
              {#if c.status}<div>
                  <dt>Review</dt>
                  <dd>{c.status}</dd>
                </div>{/if}
            </dl>
          {/each}
          {#each claim?.claims ?? [] as c (c)}
            <p class="small">
              <span class="faint">Accepted claim</span> <span class="mono">{c}</span>
            </p>
          {/each}
          {#each claim?.decisions ?? [] as d (d)}
            <p class="small"><span class="faint">Decision</span> <span class="mono">{d}</span></p>
          {/each}
          {#if !claim?.evidence.length && !loading}
            <p class="muted" data-testid="citation-no-source">
              {own.note
                ? 'Not available without the cited facts.'
                : evidence.phase !== 'ready'
                  ? 'Not available, because the evidence could not be read.'
                  : claim
                    ? UNSAMPLED
                    : 'There is no fact to find a source for.'}
            </p>
          {/if}
        </li>

        <li>
          <h3>Commit</h3>
          {#if commit != null}
            <p class="jumps">
              <span
                >{report ? 'The report was built from' : 'The answer read'} commit {commit}.</span
              >
              <RevisionLinks ds={own.ds} branch={own.branch ?? MAIN} seq={commit} />
            </p>
          {:else if !loading}
            <p class="muted">
              {report
                ? 'The commit this report was built from is not known.'
                : own.at
                  ? `The answer read ${own.at}.`
                  : 'The commit this answer read is not known.'}
            </p>
          {/if}
          {#if claim?.readAt != null && claim.readAt !== commit}
            <p class="small faint">Its evidence was read at commit {claim.readAt}.</p>
          {/if}
          {#if own.note}
            <!-- nothing was read, so nothing is claimed about the graph since -->
          {:else if fresh === 'stale'}
            <p data-testid="citation-stale">
              <span class="badge warn">Stale</span>
              {#if report?.replaced}The report has been replaced since this answer.
              {:else if commit != null && trace.head && trace.head.changedAt > commit}
                The graph has changed since, and is at commit {trace.head.head}.
                <a
                  href={diffGraphHref(
                    resolve('/explore'),
                    own.ds,
                    `commit:${trace.head.head}`,
                    `commit:${commit}`,
                    { branch: own.branch },
                  )}>See what changed</a
                >
              {:else if report}The report is marked stale.
              {:else}A report behind this sentence is stale.{/if}
            </p>
          {:else if fresh === 'current'}
            <p class="muted">The graph has not changed since.</p>
          {:else if trace.headError}
            <p class="muted" role="status">
              Whether the graph has changed since could not be checked. {errorMessage(
                trace.headError,
              )}
            </p>
          {/if}
        </li>
      </ol>

      <section aria-label="How it was retrieved">
        <h3>How it was retrieved</h3>
        <HitAttribution signals={own.retrieval} subject="this sentence" expanded />
      </section>
    </div>
  </Modal>
{/each}

<style>
  .trace {
    display: grid;
    gap: var(--sp-4);
    min-width: 0;
  }
  .chain {
    margin: 0;
    padding: 0 0 0 var(--sp-5);
    display: grid;
    gap: var(--sp-4);
  }
  .chain > li {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .chain > li::marker {
    color: var(--text-3);
    font-weight: 600;
  }
  h3 {
    margin: 0 0 4px;
    font-size: var(--fs-sm);
    font-weight: 600;
  }
  p {
    margin: 2px 0;
  }
  .small {
    font-size: var(--fs-sm);
  }
  .cell {
    margin-right: var(--sp-2);
  }
  blockquote {
    margin: 2px 0;
    padding-left: var(--sp-2);
    border-left: 2px solid var(--border-strong);
  }
  fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
    max-height: 14rem;
    overflow: auto;
  }
  legend {
    padding: 0;
  }
  .claim {
    display: flex;
    gap: var(--sp-2);
    align-items: baseline;
    padding: 3px 6px;
    border-radius: var(--r-sm);
    cursor: pointer;
  }
  .claim:hover {
    background: var(--hover);
  }
  .claim.on {
    background: var(--spark-soft);
  }
  .jumps {
    display: flex;
    flex-wrap: wrap;
    gap: 2px var(--sp-2);
  }
  .source {
    margin: 4px 0;
    font-size: var(--fs-sm);
  }
  .source + .source {
    padding-top: 4px;
    border-top: 1px solid var(--border);
  }
  .source > div {
    display: grid;
    grid-template-columns: 7rem minmax(0, 1fr);
  }
  dt {
    color: var(--text-2);
  }
  dd {
    margin: 0;
  }
</style>
