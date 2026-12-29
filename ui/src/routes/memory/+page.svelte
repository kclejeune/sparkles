<script lang="ts">
  // Memory: an overview of what agents wrote into a dataset (C18 §8.7). The agents and
  // sources come from SPARQL 1.2 reifier queries over the caller's view (C17 §3.2), the
  // review branches from the branch list, and the settings from `/$/memory/{ds}`. Search
  // memory runs `recall` as an agent would. The server applies the caller's grants, so the
  // page shows whatever the queries return. The Inbox tab is the review inbox of §8.9.
  import { untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { base } from '$lib/base';
  import { page } from '$app/state';
  import * as api from '$lib/api';
  import type { Term } from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import * as askApi from '$lib/ask-api';
  import { fmtInt } from '$lib/format';
  import {
    ACTIVITY_QUERY,
    AGENTS_QUERY,
    graphPrefixes,
    isReviewBranch,
    LISTING_LIMIT,
    listed,
    principalName,
    recordedAt,
    SOURCES_QUERY,
  } from '$lib/memory';
  import { reviewHref } from '$lib/review';
  import * as reviewApi from '$lib/review-api';
  import { LatestRun } from '$lib/supersede';
  import Icon from '$components/Icon.svelte';
  import EntityMatches from '$components/EntityMatches.svelte';
  import InboxPanel from '$components/InboxPanel.svelte';
  import SourceWithdrawalExplorer from '$components/SourceWithdrawalExplorer.svelte';
  import type { WithdrawalTarget } from '$lib/source-withdrawal';
  import { reviewCounts } from '$lib/review-count.svelte';
  import IngestSettings from '$components/IngestSettings.svelte';
  import PageSearch from '$components/PageSearch.svelte';
  import StatChips, { type StatChip } from '$components/StatChips.svelte';
  import MemoryFilters from '$components/MemoryFilters.svelte';
  import { branchParam, onBranch } from '$lib/branches';
  import { resourceParams } from '$lib/explore-scope';
  import type { MemoryFilter } from '$lib/memory';
  import RecallView from '$components/RecallView.svelte';
  import TermView from '$components/TermView.svelte';

  const ds = $derived(app.current);
  type Tab = 'overview' | 'inbox' | 'matches';
  const tab = $derived.by<Tab>(() => {
    const t = page.url.searchParams.get('tab');
    return t === 'inbox' || t === 'matches' ? t : 'overview';
  });
  const at = $derived(page.url.searchParams.get('at') || undefined);
  const graph = $derived(page.url.searchParams.get('graph') || undefined);
  const target = $derived(ds ? onBranch(ds, branchParam(page.url.searchParams.get('branch'))) : '');
  const actor = $derived(
    JSON.stringify([auth.who?.principal.kind, auth.who?.principal.name, auth.who?.principal.owner]),
  );
  const scope = $derived({ target, at, graph, actor });
  let filter = $state<MemoryFilter>({ graphs: new Set(), agents: new Set() });
  let inboxCount = $state<number | null>(null);
  /** The target of the withdrawal explorer, with the dataset target it was opened for. */
  let withdrawal = $state.raw<{ ds: string; target: WithdrawalTarget } | null>(null);

  function showTab(t: Tab) {
    const q = new URLSearchParams(page.url.search);
    if (t !== 'overview') q.set('tab', t);
    else q.delete('tab');
    const qs = q.toString();
    return goto(`${resolve('/memory')}${qs ? `?${qs}` : ''}`, {
      // a tab is a step that Back returns to (ROADMAP item 633)
      reset: false,
    });
  }
  const prefixes = $derived(app.prefixes(ds));

  $effect.pre(() => {
    const urlDs = page.url.searchParams.get('ds');
    untrack(() => {
      if (urlDs && urlDs !== app.current) app.setDataset(urlDs);
    });
  });

  type Row = Record<string, Term | undefined>;
  type Section<T> = { rows: T[]; error: string | null; loading: boolean };
  const empty = <T>(): Section<T> => ({ rows: [], error: null, loading: true });

  let agents = $state<Section<Row>>(empty());
  let sources = $state<Section<Row>>(empty());
  let activity = $state<Section<Row>>(empty());
  let review = $state<Section<api.Branch>>(empty());
  let settings = $state<askApi.MemorySettings | null>(null);
  let settingsError = $state<string | null>(null);
  const runs = new LatestRun();

  async function section(
    key: string,
    load: () => Promise<Row[]>,
    set: (s: Section<Row>) => void,
    name: string,
  ) {
    const owns = runs.claim(key);
    set({ rows: [], error: null, loading: true });
    try {
      const rows = await load();
      if (owns() && ds === name) set({ rows, error: null, loading: false });
    } catch (e) {
      if (owns() && ds === name) set({ rows: [], error: api.errorMessage(e), loading: false });
    }
  }

  $effect(() => {
    const name = ds;
    const current = scope;
    searching = false;
    searchError = null;
    found = null;
    text = untrack(() => {
      const params = page.url.searchParams;
      return params.get('ds') === name ? (params.get('q') ?? '') : '';
    });
    if (!name || !auth.loaded) return;
    untrack(() => loadOverview(name, current));
    return () => runs.abortAll();
  });

  function loadOverview(name: string, current: typeof scope) {
    const owns = runs.claim('overview');
    // The provenance listings all read GRAPH ?g.
    const listingScope = {
      at: current.at,
      namedGraphUris: current.graph ? [current.graph] : undefined,
    };
    void section(
      'agents',
      // the last write of an agent whose activities have a time, when some have none,
      // whatever reading the dataset sets (roadmap item 1064)
      () =>
        api.select(current.target, AGENTS_QUERY, {
          ...listingScope,
          aggregateErrors: 'sparkles',
        }),
      (s) => (agents = s),
      name,
    );
    void section(
      'sources',
      () => api.select(current.target, SOURCES_QUERY, listingScope),
      (s) => (sources = s),
      name,
    );
    void section(
      'activity',
      () => api.select(current.target, ACTIVITY_QUERY, listingScope),
      (s) => (activity = s),
      name,
    );
    review = empty();
    api.branches(name).then(
      (l) => {
        if (owns())
          review = {
            rows: l.branches.filter((b) => isReviewBranch(b.name)),
            error: null,
            loading: false,
          };
      },
      (e) => {
        if (owns())
          review = {
            rows: [],
            error: e instanceof api.ApiError && e.status === 404 ? null : api.errorMessage(e),
            loading: false,
          };
      },
    );
    inboxCount = null;
    reviewApi.inbox(name).then(
      (r) => {
        if (owns() && ds === name) inboxCount = r.open;
      },
      () => {},
    );
    settings = null;
    settingsError = null;
    askApi.memorySettings(name).then(
      (s) => {
        if (owns() && ds === name) settings = s;
      },
      (e) => {
        if (owns() && ds === name)
          settingsError =
            e instanceof api.ApiError && e.status === 404
              ? 'This server has no memory settings.'
              : api.errorMessage(e);
      },
    );
  }

  /** Activities once each: the query gives a row per label. */
  const activities = $derived.by(() => {
    const seen = new Set<string>();
    return activity.rows.filter((r) => {
      const k = v(r.act);
      if (seen.has(k)) return false;
      seen.add(k);
      return true;
    });
  });

  /** The counts that head the overview, once the queries have answered. */
  const chips = $derived.by<StatChip[]>(() => {
    if (agents.loading || sources.loading || activity.loading) return [];
    const facts = agents.rows.reduce((t, r) => t + n(r.facts), 0);
    const plural = (k: number, one: string, many: string) => (k === 1 ? one : many);
    // the agents and sources are listings cut at LISTING_LIMIT rows, so their counts, and the
    // facts of the agents listed, are lower bounds when a listing is full
    const cut = agents.rows.length >= LISTING_LIMIT;
    const out: StatChip[] = [
      {
        key: 'facts',
        value: cut ? `${fmtInt(facts)}+` : fmtInt(facts),
        label: plural(facts, 'fact', 'facts'),
        title: cut ? 'The facts of the first agents the listing reads' : undefined,
      },
      {
        key: 'agents',
        value: listed(agents.rows.length),
        label: plural(agents.rows.length, 'agent', 'agents'),
      },
      {
        key: 'sources',
        value: listed(sources.rows.length),
        label: plural(sources.rows.length, 'source', 'sources'),
      },
      {
        key: 'branches',
        value: fmtInt(review.rows.length),
        label: plural(review.rows.length, 'review branch', 'review branches'),
      },
    ];
    if (inboxCount != null)
      out.push({
        key: 'inbox',
        value: fmtInt(inboxCount),
        label: 'open in the inbox',
        href: `${resolve('/memory')}?ds=${encodeURIComponent(ds ?? '')}&tab=inbox`,
      });
    return out;
  });

  // --- search ---------------------------------------------------------------------------
  let text = $state(page.url.searchParams.get('q') ?? '');
  let searching = $state(false);
  let found = $state<askApi.RecallResult | null>(null);
  let searchError = $state<string | null>(null);

  $effect(() => {
    void text;
    void tab;
    runs.claim('search');
    found = null;
    searching = false;
    searchError = null;
  });

  async function search() {
    const name = ds;
    const q = text.trim();
    if (!name || !q) return;
    const selected = scope;
    const latest = runs.claim('search');
    const owns = () => latest() && selected === scope && q === text.trim() && tab === 'overview';
    found = null;
    filter = { graphs: new Set(), agents: new Set() };
    searching = true;
    searchError = null;
    try {
      const r = await askApi.recall(
        selected.target,
        { query: q, at: selected.at, graphs: selected.graph ? [selected.graph] : undefined },
        runs.signal('search'),
      );
      if (owns()) found = r;
    } catch (e) {
      if (owns()) {
        found = null;
        searchError = api.errorMessage(e);
      }
    } finally {
      if (owns()) searching = false;
    }
  }

  function openIri(iri: string, revision = at) {
    goto(`${resolve('/explore')}?${resourceParams(target, iri, graph, revision)}&view=memory`);
  }

  /** The text of a term (empty for none or a triple term). */
  const v = (t: Term | undefined) => (t && t.type !== 'triple' ? t.value : '');
  const n = (t: Term | undefined) => Number(v(t)) || 0;
  const when = (t: Term | undefined) => (v(t) ? recordedAt(v(t)) : '');
  import { useCommands, useSearchField } from '$lib/launcher.svelte';
  useSearchField('input[aria-label="Search memory"]', () =>
    tab !== 'overview' ? showTab('overview') : undefined,
  );
  useCommands(() => [
    { id: 'memory.inbox', label: 'Open review inbox', run: () => showTab('inbox') },
    { id: 'memory.matches', label: 'Open entity matches', run: () => showTab('matches') },
    { id: 'memory.overview', label: 'Open memory overview', run: () => showTab('overview') },
  ]);
</script>

<svelte:head><title>Memory{ds ? ` · ${ds}` : ''} | Sparkles</title></svelte:head>

<div class="page page-container">
  <header class="page-head">
    <div>
      <h1>Memory</h1>
      <p class="muted">
        Facts, sources and activity that agents recorded in {#if ds}<span class="mono"
            >{target}</span
          >{#if graph || at}{' '}· {graph ?? 'visible graphs'} · {at ?? 'head'}{/if}{:else}this
          dataset{/if}.
      </p>
    </div>
  </header>

  {#if !ds}
    <div class="empty">
      <p>No dataset selected.</p>
      <a class="btn" href={resolve('/datasets')}>Go to Datasets</a>
    </div>
  {:else}
    <div class="tabs" role="tablist" aria-label="Memory views">
      <button
        class="tab"
        role="tab"
        aria-selected={tab === 'overview'}
        onclick={() => showTab('overview')}>Overview</button
      >
      <button
        class="tab"
        role="tab"
        aria-selected={tab === 'inbox'}
        onclick={() => showTab('inbox')}
        >Inbox{#if inboxCount != null}
          <span class="count">{fmtInt(inboxCount)}</span>{/if}</button
      >
      <button
        class="tab"
        role="tab"
        aria-selected={tab === 'matches'}
        onclick={() => showTab('matches')}>Entity matches</button
      >
    </div>
    {#if tab === 'inbox'}
      {#key ds}
        <p>Live review queue for {ds} · main</p>
        <details class="panel panel-body">
          <summary>Effective memory policy and saved tool schemas</summary>
          {#if settings}
            <p>Unreviewed graphs · {settings.agentGraphs.join(', ') || 'none'}</p>
            <p>Consolidated graph · {settings.consolidatedGraph ?? 'unset'}</p>
            {#each Object.entries(settings.agents ?? {}) as [agent, rule] (agent)}
              <p>{agent} · conversation facts · {rule.conversationFacts}</p>
            {/each}
          {:else}<p>{settingsError ?? 'Loading policy…'}</p>{/if}
          <a href={resolve('/datasets/[name]', { name: ds }) + '?tab=settings'}
            >Review dataset settings</a
          >
          {#await api.storedQueries(ds)}
            <p>Loading saved tools…</p>
          {:then tools}
            {#each tools.filter((t) => t.mcp) as tool (tool.name)}
              <details>
                <summary>{tool.name} · v{tool.version.version}</summary>
                <p>
                  {tool.description ?? tool.kind} · {tool.results ?? 'Result schema unspecified'}
                </p>
                <pre style="white-space:pre-wrap;overflow-wrap:anywhere">{JSON.stringify(
                    tool.parameters ?? {},
                    null,
                    2,
                  )}</pre>
              </details>
            {:else}<p>No saved tools are exposed.</p>{/each}
          {:catch e}<p>Saved tools unavailable. {api.errorMessage(e)}</p>{/await}
        </details>
        <InboxPanel
          {ds}
          oncount={(n) => {
            // the sidebar's badge follows the reviewer's actions
            if (inboxCount != null && n !== inboxCount) void reviewCounts.refresh(ds);
            inboxCount = n;
          }}
        />
      {/key}
    {:else if tab === 'matches'}
      {#key target}
        <EntityMatches
          ds={target}
          {prefixes}
          canWrite={auth.can(ds, 'write')}
          scope={{ at, graph }}
          onopen={(iri) => openIri(iri, '')}
        />
      {/key}
    {:else}
      <StatChips items={chips} label="Memory counts" />
      <!-- the page's search is a field across the content, as on Browse (ROADMAP item 633) -->
      <PageSearch
        bind:value={text}
        label="Search memory"
        placeholder="Search what agents remember"
        busy={searching}
        onsubmit={() => void search()}
      />
      {#if searchError}
        <div class="error-box">{searchError}</div>
      {:else if found}
        <section class="panel" aria-label="Memory search results">
          <div class="panel-body card-body">
            {#if found.entities.length === 0}
              <p class="faint">No matches.</p>
            {:else}
              <p>
                {target} · {graph ?? 'Visible graphs'} · commit {found.commit ??
                  'unknown'}{found.truncated ? ' · partial results' : ''}
              </p>
              <div class="row" style="flex-wrap:wrap">
                <MemoryFilters result={found} bind:filter />
              </div>
              <RecallView
                {filter}
                result={found}
                {prefixes}
                onopen={(iri) =>
                  openIri(iri, found?.commit != null ? `commit:${found.commit}` : at)}
              />
            {/if}
          </div>
        </section>
      {/if}

      <div class="grid panel-grid">
        <section class="panel" aria-label="Agents">
          <div class="panel-head"><h2>Agents</h2></div>
          <div class="panel-body card-body">
            {#if agents.loading}
              <p class="faint"><span class="spinner"></span></p>
            {:else if agents.error}
              <div class="error-box">{agents.error}</div>
            {:else if agents.rows.length === 0}
              <p class="faint">No facts recorded yet.</p>
            {:else}
              <table class="data">
                <thead>
                  <tr><th>Agent</th><th>Graphs</th><th class="num">Facts</th><th>Last write</th></tr
                  >
                </thead>
                <tbody>
                  {#each agents.rows as r (v(r.agent))}
                    <tr>
                      <td class="tw:whitespace-nowrap" title={v(r.agent)}
                        >{principalName(v(r.agent))}</td
                      >
                      <td class="mono small">
                        {#each graphPrefixes(v(r.graphs).split(' ').filter(Boolean)) as g (g)}
                          <div>{g}</div>
                        {/each}
                      </td>
                      <td class="num">{fmtInt(n(r.facts))}</td>
                      <td class="small">{when(r.last)}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            {/if}
          </div>
        </section>

        <section class="panel" aria-label="Sources">
          <div class="panel-head">
            <h2>Sources</h2>
            {#if !at}<button
                class="btn sm"
                onclick={() => (withdrawal = { ds: target, target: { kind: 'claim', iri: '' } })}
                >Preview a claim withdrawal</button
              >{/if}
          </div>
          <div class="panel-body card-body">
            {#if sources.loading}
              <p class="faint"><span class="spinner"></span></p>
            {:else if sources.error}
              <div class="error-box">{sources.error}</div>
            {:else if sources.rows.length === 0}
              <p class="faint">No facts cite a source yet.</p>
            {:else}
              <table class="data">
                <thead
                  ><tr
                    ><th>Source</th><th class="num">Facts</th>{#if !at}<th>Withdrawal</th>{/if}</tr
                  ></thead
                >
                <tbody>
                  {#each sources.rows as r (v(r.source))}
                    <tr>
                      <td class="mono small"
                        ><TermView term={r.source} {prefixes} onopen={openIri} /></td
                      >
                      <td class="num">{fmtInt(n(r.facts))}</td>
                      {#if !at}<td>
                          <!-- a passage belongs to its source, which is what is withdrawn -->
                          {#if r.source?.type === 'uri' && !v(r.source).includes('#char=')}
                            <button
                              class="btn sm"
                              aria-label={`Preview withdrawal of ${v(r.source)}`}
                              onclick={() =>
                                (withdrawal = {
                                  ds: target,
                                  target: { kind: 'source', iri: v(r.source) },
                                })}>Preview withdrawal</button
                            >
                          {/if}
                        </td>{/if}
                    </tr>
                  {/each}
                </tbody>
              </table>
            {/if}
          </div>
        </section>

        <section class="panel" aria-label="Recent activity">
          <div class="panel-head"><h2>Recent activity</h2></div>
          <div class="panel-body card-body">
            {#if activity.loading}
              <p class="faint"><span class="spinner"></span></p>
            {:else if activity.error}
              <div class="error-box">{activity.error}</div>
            {:else if activities.length === 0}
              <p class="faint">No activity yet.</p>
            {:else}
              <ol class="timeline act">
                {#each activities as r (v(r.act))}
                  <li style:--dot="var(--spark)">
                    <div class="act-head">
                      <span class="small faint">{when(r.time)}</span>
                      <span class="who">{principalName(v(r.agent))}</span>
                    </div>
                    {#if r.label}<div>{v(r.label)}</div>{/if}
                    <div class="faint small mono">{v(r.g)}</div>
                  </li>
                {/each}
              </ol>
            {/if}
          </div>
        </section>

        <section class="panel" aria-label="Review branches">
          <div class="panel-head"><h2>Review branches</h2></div>
          <div class="panel-body card-body">
            {#if review.loading}
              <p class="faint"><span class="spinner"></span></p>
            {:else if review.error}
              <div class="error-box">{review.error}</div>
            {:else if review.rows.length === 0}
              <p class="faint">No open review branches.</p>
            {:else}
              <ul class="plain">
                {#each review.rows as b (b.name)}
                  <li>
                    <a class="mono" href={reviewHref(base, ds, b.name)}>{b.name}</a>
                    <span class="faint small"
                      >{b.ahead} commit{b.ahead === 1 ? '' : 's'} ahead · {b.modified.slice(
                        0,
                        10,
                      )}</span
                    >
                    {#if b.note}<span class="small">{b.note}</span>{/if}
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        </section>

        <section class="panel" aria-label="Memory settings">
          <div class="panel-head"><h2>Settings</h2></div>
          <div class="panel-body card-body">
            {#if settingsError}
              <p class="faint">{settingsError}</p>
            {:else if !settings}
              <p class="faint"><span class="spinner"></span></p>
            {:else}
              <dl class="kv">
                <dt>Agent graphs</dt>
                <dd>
                  {#each settings.agentGraphs as g (g)}<div class="mono small">{g}</div>{:else}<span
                      class="faint">None, so no facts are treated as unreviewed</span
                    >{/each}
                </dd>
                <dt>Consolidated graph</dt>
                <dd class="mono small">{settings.consolidatedGraph ?? '—'}</dd>
                <dt>Agents</dt>
                <dd>
                  {#each Object.entries(settings.agents) as [a, cfg] (a)}<div>
                      {a}
                      <span class="faint small">conversation facts {cfg.conversationFacts}</span>
                    </div>{:else}<span class="faint">no per-agent settings</span>{/each}
                </dd>
              </dl>
            {/if}
          </div>
        </section>
        {#key ds}
          <IngestSettings ds={ds ?? ''} canAdmin={auth.can(ds, 'admin')} />
        {/key}
      </div>
    {/if}
  {/if}
</div>

{#if withdrawal && withdrawal.ds === target && !at}
  <SourceWithdrawalExplorer
    ds={withdrawal.ds}
    target={withdrawal.target}
    {prefixes}
    canWrite={auth.can(ds, 'write')}
    suggestions={{
      source: sources.rows.map((r) => v(r.source)).filter((iri) => iri && !iri.includes('#char=')),
    }}
    onapplied={() => ds && loadOverview(ds, scope)}
    onclose={() => (withdrawal = null)}
  />
{/if}

<style>
  .page {
    /* The page is a scroll container with the height of the content area. Without this,
       its auto rows shrink to fit that height, and a card that scrolls sideways (its
       automatic minimum height is 0) is squeezed to a sliver. Rows that keep their
       content height make the page scroll instead. */
    grid-auto-rows: max-content;
    overflow: auto;
  }
  .grid {
    --panel-min: 420px;
  }
  .card-body {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-2);
    align-content: start;
    min-width: 0;
    overflow-x: auto;
  }
  .data {
    width: 100%;
    border-collapse: collapse;
    font-size: var(--fs-sm);
  }
  .data th,
  .data td {
    text-align: left;
    padding: 4px 8px 4px 0;
    vertical-align: top;
    overflow-wrap: anywhere;
  }
  .data th {
    color: var(--text-2);
    font-weight: 500;
  }
  .num {
    text-align: right !important;
    font-variant-numeric: tabular-nums;
  }
  .plain {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 4px;
    font-size: var(--fs-sm);
  }
  .plain li {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: baseline;
    overflow-wrap: anywhere;
  }
  .act {
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
  .act-head {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px var(--sp-2);
  }
  .who {
    font-weight: 600;
  }
  .kv {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 4px 12px;
    margin: 0;
    font-size: var(--fs-sm);
  }
  .kv dt {
    color: var(--text-2);
  }
  .kv dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
