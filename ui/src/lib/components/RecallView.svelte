<script lang="ts">
  // A recall result (C17 §5.5) for people: each entity's facts grouped by predicate with
  // citation markers, status badges and conflicts, and the citations a marker expands.
  import type { RecallEntity, RecallResult, RecallSuperseded } from '$lib/ask-api';
  import { parseCompact, quotation } from '$lib/compact';
  import {
    conflictsOf,
    confidence,
    citationPasses,
    FACT_STATE,
    filterFacts,
    groupByPredicate,
    pastState,
    predicateWords,
    principalName,
    recordedAt,
    type FactState,
    type MemoryFilter,
  } from '$lib/memory';
  import { iriForm } from '$lib/iri-form.svelte';
  import type { Lit } from '$lib/ontology';
  import type { PrefixMap } from '$lib/rdf';
  import type { Signal } from '$lib/retrieval';
  import FactProvenance from './FactProvenance.svelte';
  import HitAttribution from './HitAttribution.svelte';
  import TermView from './TermView.svelte';

  let {
    result,
    prefixes,
    filter = { graphs: new Set(), agents: new Set() },
    entities,
    superseded = [],
    onopen,
    showHeader = true,
    attribution,
  }: {
    result: RecallResult;
    prefixes: PrefixMap;
    filter?: MemoryFilter;
    /** The entities to show (all of the result's by default). */
    entities?: RecallEntity[];
    /** Superseded facts to show inline, struck through. */
    superseded?: RecallSuperseded[];
    onopen?: (iri: string) => void;
    showHeader?: boolean;
    /** Why an entity was retrieved, shown under its header when given. */
    attribution?: (e: RecallEntity) => Signal[];
  } = $props();

  const all = $derived({ ...prefixes, ...result.prefixes });
  const term = (s: string) => parseCompact(s, all);
  /** The labels the result carries, so that a fact names what it is about. */
  const labels = $derived(
    new Map<string, Lit[]>(
      result.entities.flatMap((e) => {
        const t = parseCompact(e.iri, all);
        return e.label && t.type === 'uri' ? [[t.value, [{ '@value': e.label }]]] : [];
      }),
    ),
  );
  const readable = $derived(iriForm.mode === 'label' && !iriForm.raw);
  const byId = $derived(new Map(result.citations.map((c) => [String(c.id), c])));
  /** Citations expanded under the facts, in the order they were opened. */
  let open = $state<string[]>([]);
  const toggle = (id: number | string) => {
    const k = String(id);
    open = open.includes(k) ? open.filter((x) => x !== k) : [...open, k];
  };
  /** Whether the filtered result also states another value for another subject's fact. */
  const contested = (s: string, p: string, o: string) => {
    const values =
      conflictsOf(result.conflicts, s)
        .find((c) => c.p === p)
        ?.values.filter((v) => citationPasses(byId.get(String(v.citation)), filter)) ?? [];
    return values.length > 1 && values.some((v) => v.o === o);
  };
  const shown = $derived(entities ?? result.entities);
  const visible = $derived(
    new Set(
      shown.flatMap((e) =>
        filterFacts(e.facts, result.citations, filter).map((f) => String(f.citation)),
      ),
    ),
  );
  $effect(() => {
    void result;
    open = [];
  });
</script>

{#snippet state(s: FactState)}
  <span class="badge {FACT_STATE[s].tone}" title={FACT_STATE[s].title}>{FACT_STATE[s].label}</span>
{/snippet}

{#snippet predicate(p: string, incoming = false)}
  <h5 class="pred">
    {#if readable}<span title={p}>{predicateWords(p, all)}</span>{:else}<span class="mono"
        ><TermView term={term(p)} prefixes={all} /></span
      >{/if}
    {#if incoming}<span class="badge" title="Another resource is the subject of these facts"
        >incoming</span
      >{/if}
  </h5>
{/snippet}

{#snippet past(h: RecallSuperseded)}
  <div class="val gone">
    <div class="vline">
      <span class="vo"><TermView term={term(h.o)} prefixes={all} {labels} /></span>
      {@render state(pastState(h))}
    </div>
    <FactProvenance fact={h} record={h} prefixes={all} {onopen} />
  </div>
{/snippet}

{#snippet marker(id: number | string)}
  <button
    class="cite"
    class:on={open.includes(String(id))}
    aria-expanded={open.includes(String(id))}
    title="Show citation {id}"
    onclick={() => toggle(id)}>[{id}]</button
  >
{/snippet}

<div class="recall">
  {#each shown as e (e.iri)}
    {@const facts = filterFacts(e.facts, result.citations, filter)}
    {@const groups = groupByPredicate(facts, e.iri)}
    {@const gone = superseded.filter((h) => h.s === e.iri)}
    <section class="entity" aria-label="Facts about {e.label ?? e.iri}">
      {#if showHeader}
        <h4 class="ehead">
          <TermView term={term(e.iri)} prefixes={all} {labels} {onopen} />
          {#if e.label && !readable}<span>{e.label}</span>{/if}
          {#each e.types as t (t)}<span class="badge iri">{t}</span>{/each}
          <span class="faint small"
            >{e.seed != null ? `seed ${e.seed}` : ''}{e.hop ? ` · hop ${e.hop}` : ''}</span
          >
        </h4>
      {/if}
      {#if attribution}<HitAttribution signals={attribution(e)} subject={e.label ?? e.iri} />{/if}
      {#if groups.length === 0 && gone.length === 0}
        <p class="faint small">No facts to show.</p>
      {/if}
      <div class="cards">
        {#each groups as g (`${g.incoming} ${g.p}`)}
          {@const hist = g.incoming ? [] : gone.filter((h) => h.p === g.p)}
          {@const conflict = g.incoming
            ? undefined
            : conflictsOf(result.conflicts, e.iri).find((c) => c.p === g.p)}
          {@const alternatives =
            conflict?.values.filter((v) =>
              facts.some(
                (f) =>
                  f.s === e.iri &&
                  f.p === g.p &&
                  f.o === v.o &&
                  String(f.citation) === String(v.citation),
              ),
            ) ?? []}
          {@const clash = alternatives.length > 1}
          <article
            class="fact"
            class:clash={!!clash}
            aria-label={g.incoming ? `${g.p} (incoming)` : g.p}
          >
            {@render predicate(g.p, g.incoming)}
            {#each g.values as v (`${v.s} ${v.o}`)}
              <div class="val" data-status={v.status ?? ''}>
                <div class="vline">
                  <span class="vo"
                    >{#if g.incoming}<TermView
                        term={term(v.s)}
                        prefixes={all}
                        {labels}
                        {onopen}
                      /><span class="faint">{' → '}</span>{/if}<TermView
                      term={term(v.o)}
                      prefixes={all}
                      {labels}
                      {onopen}
                    /></span
                  >
                  <span class="chips">
                    {@render state(
                      (clash && alternatives.some((a) => a.o === v.o)) ||
                        (g.incoming && contested(v.s, g.p, v.o))
                        ? 'disputed'
                        : 'active',
                    )}
                    {#if v.status}<span class="badge status {v.status}">{v.status}</span>{/if}
                  </span>
                </div>
                {#each v.citations as id (id)}
                  {@const c = byId.get(String(id))}
                  <p class="prov">
                    {@render marker(id)}
                    {#if confidence(c?.confidence) !== 'unknown'}<span class="badge"
                        >confidence {confidence(c?.confidence)}</span
                      >{/if}
                    {#if c?.by}<span class="by" title={c.by}>{principalName(c.by)}</span>{/if}
                    {#if c?.at}<time datetime={c.at} title="Recorded {c.at}"
                        >{recordedAt(c.at)}</time
                      >{/if}
                    {#if c?.source}<span class="src"
                        ><TermView term={term(c.source)} prefixes={all} {onopen} /></span
                      >{/if}
                    {#if c?.quote}<q class="quote">{quotation(c.quote).text}</q>{/if}
                  </p>
                  <FactProvenance
                    fact={{ s: v.s, p: g.p, o: v.o }}
                    record={c}
                    prefixes={all}
                    {onopen}
                  />
                {/each}
              </div>
            {/each}
            {#each hist as h (h.reifier)}
              {@render past(h)}
            {/each}
            {#if clash}
              <p class="conflict small" role="note">
                <strong>Conflict</strong>
                {#each alternatives as v, i (i)}{#if i}<span class="faint"> · </span>{/if}<span
                    ><TermView term={term(v.o)} prefixes={all} {labels} /></span
                  >
                  {@render marker(v.citation)}{/each}
              </p>
            {/if}
          </article>
        {/each}
        {#each gone.filter((h) => !groups.some((g) => !g.incoming && g.p === h.p)) as h (h.reifier)}
          <article class="fact" aria-label={h.p}>
            {@render predicate(h.p)}
            {@render past(h)}
          </article>
        {/each}
      </div>
    </section>
  {/each}

  {#if open.length}
    <div class="citations" aria-label="Citations">
      {#each open as id (id)}
        {@const c = byId.get(id)}
        {#if c && visible.has(id) && citationPasses(c, filter)}
          <dl class="citation" aria-label="Citation {id}">
            <dt class="cid">
              <button class="cite on" onclick={() => toggle(id)} aria-label="Hide citation {id}"
                >[{id}]</button
              >
            </dt>
            <dd class="cbody">
              <div class="kv">
                <span class="faint">graph</span><span class="mono">{c.graph}</span>
              </div>
              {#if c.source}
                <div class="kv">
                  <span class="faint">source</span><span class="mono"
                    ><TermView term={term(c.source)} prefixes={all} {onopen} /></span
                  >
                </div>
              {/if}
              {#if c.quote}
                <div class="kv">
                  <span class="faint">quote</span><q>{quotation(c.quote).text}</q>
                </div>
              {/if}
              <div class="kv">
                <span class="faint">Recorded by</span><span
                  >{principalName(c.recordedBy ?? 'unknown')}</span
                >
              </div>
              <div class="kv">
                <span class="faint">Validity</span><span
                  >{c.validFrom ?? 'unknown'} → {c.validTo ?? 'unknown'}</span
                >
              </div>
              <div class="kv">
                <span class="faint">Observation</span><span>{c.observedAt ?? 'unknown'}</span>
              </div>
              <div class="kv">
                <span class="faint">Recorded</span><span>{c.at ?? 'unknown'}</span>
              </div>
              <div class="kv">
                <span class="faint">Read commit</span><span>{result.commit ?? 'unknown'}</span>
              </div>
              <div class="kv">
                <span class="faint">Review</span><span
                  >{c.reviewedAt ?? 'time unknown'} · {c.status ?? 'status unknown'}</span
                >
              </div>
              <div class="kv">
                <span class="faint">Scope</span><span>{c.scope ?? 'unknown'}</span>
              </div>
              {#each result.claims?.occurrences.filter( (x) => c.claims?.includes(x.id) ) ?? [] as occurrence (occurrence.id)}
                <p>
                  {occurrence.claim} · {occurrence.state} · {occurrence.decision ?? 'No decision'}
                  {occurrence.decisionVersion ?? ''}
                </p>
              {/each}
              {#if c.by}
                <div class="kv">
                  <span class="faint">by</span><span title={c.by}>{principalName(c.by)}</span>
                </div>
              {/if}
              {#if c.confidence != null}
                <div class="kv">
                  <span class="faint">confidence</span><span>{confidence(c.confidence)}</span>
                </div>
              {/if}
              {#if c.status}
                <div class="kv">
                  <span class="faint">status</span><span class="badge status {c.status}"
                    >{c.status}</span
                  >
                </div>
              {/if}
              {#if !c.reifier}
                <div class="faint small">No reifier was supplied for this citation.</div>
              {/if}
            </dd>
          </dl>
        {/if}
      {/each}
    </div>
  {/if}
</div>

<style>
  .recall {
    display: grid;
    gap: 10px;
    min-width: 0;
  }
  .entity {
    min-width: 0;
  }
  .ehead {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 6px;
    margin: 0 0 4px;
    font-size: var(--fs-sm);
    font-weight: 600;
  }
  .cards {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 260px), 1fr));
    gap: var(--sp-2);
  }
  .fact {
    display: grid;
    gap: var(--sp-2);
    align-content: start;
    min-width: 0;
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface);
    font-size: var(--fs-sm);
  }
  .fact.clash {
    border-color: color-mix(in srgb, var(--warn) 55%, var(--border));
    box-shadow: inset 3px 0 0 var(--warn);
  }
  .prov time {
    font-variant-numeric: tabular-nums;
  }
  .pred {
    margin: 0;
    color: var(--text-2);
    font-size: var(--fs-xs);
    font-weight: 500;
    overflow-wrap: anywhere;
  }
  .val {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .val + .val {
    padding-top: var(--sp-2);
    border-top: 1px solid var(--border);
  }
  .vline {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    justify-content: space-between;
    gap: 2px var(--sp-2);
    overflow-wrap: anywhere;
  }
  .vo {
    min-width: 0;
    font-size: var(--fs);
    color: var(--text);
  }
  .chips {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 4px;
  }
  .prov {
    margin: 0;
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--sp-2);
    color: var(--text-2);
    font-size: var(--fs-xs);
    overflow-wrap: anywhere;
  }
  .by {
    font-weight: 600;
  }
  .src {
    min-width: 0;
  }
  .quote {
    flex-basis: 100%;
    display: -webkit-box;
    -webkit-box-orient: vertical;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    overflow: hidden;
    font-style: italic;
  }
  .val.gone .vo {
    text-decoration: line-through;
    color: var(--text-3);
  }
  .cite {
    all: unset;
    cursor: pointer;
    color: var(--iri);
    font-size: var(--fs-xs);
    font-family: var(--font-mono);
    border-radius: 3px;
    padding: 0 1px;
  }
  .cite.on {
    background: color-mix(in srgb, var(--iri) 16%, transparent);
  }
  .cite:focus-visible {
    box-shadow: var(--focus);
  }
  .badge.status.reviewed {
    background: color-mix(in srgb, var(--ok) 14%, transparent);
    color: var(--ok);
  }
  .badge.status.unreviewed,
  .badge.status.proposed {
    background: color-mix(in srgb, var(--warn) 14%, transparent);
    color: var(--warn);
  }
  .conflict {
    margin: 4px 0 0;
    color: var(--warn);
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    align-items: baseline;
  }
  .citations {
    display: grid;
    gap: 6px;
    border-top: 1px solid var(--border);
    padding-top: 8px;
  }
  .citation {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: 6px;
    margin: 0;
    font-size: var(--fs-sm);
  }
  .cid,
  .cbody {
    margin: 0;
  }
  .cbody {
    display: grid;
    gap: 2px;
  }
  .kv {
    display: grid;
    grid-template-columns: 76px minmax(0, 1fr);
    gap: 6px;
    overflow-wrap: anywhere;
  }
</style>
