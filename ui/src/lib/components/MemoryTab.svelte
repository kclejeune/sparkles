<script lang="ts">
  // The Memory tab of a resource on the Explore page (C18 §8.7): what the caller's view
  // holds about it, with a citation per fact, and the history of superseded and retracted
  // facts. It reads `POST /{ds}/recall` with the resource as the only seed.
  import { onDestroy } from 'svelte';
  import * as api from '$lib/api';
  import * as askApi from '$lib/ask-api';
  import { parseCompact } from '$lib/compact';
  import {
    citationPasses,
    FACT_STATE,
    factChanges,
    fateLine,
    filterFacts,
    historyOf,
    pastState,
    predicateWords,
    recordedAt,
    replacements,
    uncertainChange,
    type MemoryFilter,
  } from '$lib/memory';
  import { timeFailure } from '$lib/timeline';
  import type { PrefixMap } from '$lib/rdf';
  import { isAbort, LatestRun } from '$lib/supersede';
  import Icon from './Icon.svelte';
  import { resolve } from '$app/paths';
  import { splitTarget } from '$lib/branches';
  import FactProvenance from './FactProvenance.svelte';
  import { iriForm } from '$lib/iri-form.svelte';
  import MemoryFilters from './MemoryFilters.svelte';
  import RecallView from './RecallView.svelte';
  import TermView from './TermView.svelte';
  import TimeSlider from './TimeSlider.svelte';
  import { toasts } from '$lib/app.svelte';

  let {
    ds,
    iri,
    at = '',
    graph,
    prefixes,
    onopen,
  }: {
    ds: string;
    iri: string;
    at?: string;
    graph?: string;
    prefixes: PrefixMap;
    onopen?: (iri: string) => void;
  } = $props();

  let result = $state<askApi.RecallResult | null>(null);
  let error = $state<string | null>(null);
  let loading = $state(false);
  let filter = $state<MemoryFilter>({ graphs: new Set(), agents: new Set() });
  let policy = $state('');
  let appliedPolicy = $state('');
  let comparisonError = $state('');
  let showSuperseded = $state(false);
  /** The time slider's state: the state to read (empty: the head) and, comparing, the earlier one. */
  let timeOpen = $state(false);
  let asOf = $state('');
  let from = $state('');
  let compare = $state(false);
  let slider: TimeSlider | undefined = $state();
  /** The facts at the left handle, while comparing. */
  let before = $state<askApi.RecallResult | null>(null);
  const latest = new LatestRun();
  onDestroy(() => latest.abortAll());

  async function load(name: string, seed: string, at: string, earlier: string | null) {
    const owns = latest.claim('memory');
    // a newer read supersedes this one, which stops on the server too
    const signal = latest.signal('memory');
    loading = true;
    error = null;
    comparisonError = '';
    const read = (sel: string) =>
      askApi.recall(
        name,
        {
          seeds: [seed],
          graphs: graph ? [graph] : undefined,
          reviewPolicy: appliedPolicy || undefined,
          hops: 0,
          includeSuperseded: true,
          maxTriples: 1000,
          ...(sel && sel !== 'head' ? { at: sel } : {}),
        },
        signal,
      );
    try {
      const [r, b] = await Promise.all([
        read(at),
        earlier
          ? read(earlier).then(
              (value) => ({ value }),
              (e) => ({ error: api.errorMessage(e) }),
            )
          : Promise.resolve(null),
      ]);
      if (!owns()) return;
      result = r;
      before = b && 'value' in b ? b.value : null;
      comparisonError = b && 'error' in b ? b.error : '';
      if (timeOpen) slider?.accept();
    } catch (e) {
      if (!owns() || isAbort(e)) return;
      const gone = timeOpen ? timeFailure(e) : null;
      if (gone) {
        toasts.push('error', gone.title, gone.detail);
        slider?.reject(gone);
        if (result) return;
      }
      slider?.fail();
      result = null;
      before = null;
      error =
        e instanceof api.ApiError && e.status === 404
          ? 'Memory search is not available on this server.'
          : api.errorMessage(e);
    } finally {
      if (owns()) loading = false;
    }
  }

  $effect(() => {
    void ds;
    void iri;
    void graph;
    void at;
    before = null;
    result = null;
    filter = { graphs: new Set(), agents: new Set() };
    timeOpen = false;
    compare = false;
    asOf = '';
    from = '';
    appliedPolicy = '';
    policy = '';
  });
  $effect(() => {
    // comparing reads the facts at both handles
    const earlier = timeOpen && compare && from ? from : null;
    void load(ds, iri, timeOpen ? asOf : at, earlier);
  });

  const all = $derived({ ...prefixes, ...(result?.prefixes ?? {}) });
  const previous = $derived(
    before?.entities.find(
      (e) => parseCompact(e.iri, { ...prefixes, ...before?.prefixes }).value === iri,
    ),
  );
  const entity = $derived.by(() => {
    if (!result) return;
    const present = result.entities.find((e) => parseCompact(e.iri, all).value === iri);
    if (present) return present;
    // A missing entity can itself be the entire difference between the two reads.
    const subject =
      result.superseded?.find((h) => parseCompact(h.s, all).value === iri)?.s ?? previous?.iri;
    if (subject) return { iri: subject, types: [], hop: 0, facts: [] };
  });
  const history = $derived(
    result && entity ? historyOf(result.superseded, entity.iri, filter) : [],
  );
  /** In compare mode: the facts that differ between the two reads. */
  const changes = $derived.by(() => {
    if (!before || !timeOpen || !compare) return null;

    const oldFacts = filterFacts(previous?.facts ?? [], before.citations, filter);
    const newFacts = filterFacts(entity?.facts ?? [], result?.citations ?? [], filter);
    return factChanges(oldFacts, newFacts, entity?.iri ?? iri);
  });
  const SIGN = { added: '+', superseded: '−', retracted: '−' } as const;
  const citationOf = (reifier: string | undefined) =>
    reifier
      ? result?.citations.find((c) => c.reifier === reifier && citationPasses(c, filter))?.id
      : undefined;
  /** The value that replaced a superseded fact, when the result holds the replacing fact. */
  const replacement = (h: askApi.RecallSuperseded): string | undefined => {
    const id = citationOf(replacements(h)[0]);
    return id == null
      ? undefined
      : entity?.facts.find((f) => String(f.citation) === String(id) && f.p === h.p)?.o;
  };
  const day = (t: string | undefined) => (t ? recordedAt(t.slice(0, 10)) : '?');
  const readable = $derived(iriForm.mode === 'label' && !iriForm.raw);
</script>

<div class="memory" aria-label="Memory">
  <div class="filters">
    {#if result}<MemoryFilters {result} {before} bind:filter />{/if}
    <form
      onsubmit={(e) => {
        e.preventDefault();
        appliedPolicy = policy.trim();
      }}
    >
      <label class="small"
        >Review policy <input class="input sm" size="12" bind:value={policy} /></label
      >
      <button class="btn sm" disabled={loading}>Apply</button>
    </form>
    <a href={resolve('/memory') + '?ds=' + encodeURIComponent(splitTarget(ds).name) + '&tab=inbox'}
      >Open live review queue</a
    >
    <label class="row small check">
      <input type="checkbox" bind:checked={showSuperseded} /> Show superseded
    </label>
    <button
      class="btn sm"
      aria-pressed={timeOpen}
      title="Show memory as of an earlier commit"
      onclick={() => {
        timeOpen = !timeOpen;
        if (timeOpen) asOf = at;
        else {
          compare = false;
          from = '';
          asOf = '';
        }
      }}
    >
      <Icon name="clock" size={13} /> As of{asOf ? ` ${asOf.replace('commit:', 'commit ')}` : ''}
    </button>
  </div>
  {#if timeOpen}
    <TimeSlider
      bind:this={slider}
      {ds}
      bind:at={asOf}
      bind:from
      bind:compare
      busy={loading}
      label="Memory"
      canFollow={false}
      announcement={changes
        ? `${changes.length} fact${changes.length === 1 ? '' : 's'} changed`
        : result?.commit != null
          ? `Commit ${result.commit}`
          : ''}
      onclose={() => {
        timeOpen = false;
        compare = false;
        from = '';
        asOf = '';
      }}
    />
  {/if}

  {#if comparisonError}<p role="alert">
      Uncertain differences. Earlier history is unavailable. {comparisonError}
    </p>{/if}
  {#if result?.claims}<p>
      Review policy {result.claims.policy.name} · v{result.claims.policy.version}{result.claims
        .truncated
        ? ' · partial evidence'
        : ''}
    </p>{/if}
  {#if loading}
    <p class="faint row"><span class="spinner"></span> Loading memory…</p>
  {:else if error}
    <div class="error-box">{error}</div>
  {:else if result && entity}
    {#if result.commit != null}
      <p class="faint small">
        Read at commit {result.commit}{result.truncated ? ', cut at 1,000 facts' : ''}.
      </p>
    {/if}
    {#if changes}
      <section class="changes" aria-label="Changed facts">
        <h4 class="sub">
          Changed since commit {before?.commit ?? ''} <span class="faint">{changes.length}</span>
        </h4>
        {#if before?.truncated || result.truncated || before?.commit == null || result.commit == null}
          <p>Uncertain differences. At least one read is incomplete.</p>
        {/if}
        {#if changes.length === 0}
          <p class="faint small">No changes in the returned facts.</p>
        {:else}
          <ul class="history">
            {#each changes as c (JSON.stringify([c.kind, c.s, c.p, c.o]))}
              {@const uncertain = before && uncertainChange(c, before, result)}
              <li class="change {c.kind}">
                <span class="sign" aria-hidden="true">{SIGN[c.kind]}</span>
                {#if c.s !== entity.iri}<span class="mono"
                    ><TermView term={parseCompact(c.s, all)} prefixes={all} {onopen} /></span
                  >{/if}
                <span class="mono"><TermView term={parseCompact(c.p, all)} prefixes={all} /></span>
                <span class="mono"
                  ><TermView term={parseCompact(c.o, all)} prefixes={all} {onopen} /></span
                >
                <span class="faint small"
                  >{uncertain
                    ? 'Uncertain · ' + (c.kind === 'added' ? 'newly visible' : 'no longer visible')
                    : c.kind}</span
                >
              </li>
            {/each}
          </ul>
        {/if}
      </section>
    {/if}
    <RecallView
      {result}
      {prefixes}
      {filter}
      entities={[entity]}
      superseded={showSuperseded ? history : []}
      {onopen}
      showHeader={false}
    />
    <h4 class="sub">History <span class="faint">{history.length}</span></h4>
    {#if history.length === 0}
      <p class="faint small">No matching history was returned. Withdrawals may be missing.</p>
    {:else}
      <ol class="timeline steps" aria-label="History">
        {#each history as h (h.reifier)}
          {@const refs = replacements(h)}
          {@const by = citationOf(refs[0])}
          {@const now = replacement(h)}
          <li
            class:retracted={!refs.length}
            style:--dot={refs.length ? 'var(--warn)' : 'var(--removed)'}
          >
            <div class="step-head">
              <span class="when small">{day(h.at)} → {day(h.invalidatedAt)}</span>
              <span
                class="badge {FACT_STATE[pastState(h)].tone}"
                title={FACT_STATE[pastState(h)].title}>{FACT_STATE[pastState(h)].label}</span
              >
            </div>
            <div class="pair">
              {#if readable}<span class="pred" title={h.p}>{predicateWords(h.p, all)}</span
                >{:else}<span class="mono pred"
                  ><TermView term={parseCompact(h.p, all)} prefixes={all} /></span
                >{/if}
              <span class="old"
                ><TermView term={parseCompact(h.o, all)} prefixes={all} {onopen} /></span
              >
              {#if now}
                <span class="arrow" aria-label="replaced by">→</span>
                <span class="new"
                  ><TermView term={parseCompact(now, all)} prefixes={all} {onopen} /></span
                >
              {/if}
            </div>
            <div class="faint small">
              {fateLine(h, refs.length === 1 ? by : undefined)} · {h.graph}
              {#if !h.invalidatedAt || !h.at || refs.some((ref) => citationOf(ref) == null)}
                · Incomplete history{/if}
            </div>
            <FactProvenance fact={h} record={h} prefixes={all} {onopen} />
          </li>
        {/each}
      </ol>
    {/if}
  {:else if result}
    <p class="faint">No memory about this resource yet.</p>
  {/if}
</div>

<style>
  .memory {
    display: grid;
    gap: 8px;
    min-width: 0;
  }
  .filters {
    display: flex;
    flex-wrap: wrap;
    gap: 8px 12px;
    align-items: flex-start;
  }
  .check {
    gap: 5px;
    cursor: pointer;
  }
  .sub {
    margin: 6px 0 0;
    font-size: var(--fs-sm);
  }
  .history {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 4px;
    font-size: var(--fs-sm);
  }
  .history li {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: baseline;
    overflow-wrap: anywhere;
  }
  .when {
    color: var(--text-2);
  }
  .steps {
    padding-top: var(--sp-1);
    font-size: var(--fs-sm);
  }
  .step-head,
  .pair {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px var(--sp-2);
    overflow-wrap: anywhere;
  }
  .pred {
    color: var(--text-2);
  }
  .old {
    text-decoration: line-through;
    color: var(--text-3);
  }
  .arrow {
    color: var(--text-2);
  }
  .new {
    font-weight: 600;
  }
  .change {
    padding-left: 6px;
    border-left: 3px solid var(--border);
  }
  .change.added {
    border-left-color: var(--added);
  }
  .change.superseded,
  .change.retracted {
    border-left-color: var(--removed);
  }
  .change.superseded .mono,
  .change.retracted .mono {
    text-decoration: line-through;
    color: var(--text-2);
  }
  .sign {
    font-weight: 700;
    min-width: 1ch;
  }
  .change.added .sign {
    color: var(--added);
  }
  .change.superseded .sign,
  .change.retracted .sign {
    color: var(--removed);
  }
</style>
