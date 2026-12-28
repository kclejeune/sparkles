<script lang="ts">
  // One dataset's files: what they take on disk, automatic compaction, the segment tier, the
  // index generations and the bytes of each branch. Five reads fill the page, and each keeps its own state, so
  // one that fails or is refused does not blank or fake the others.
  import { onMount, untrack } from 'svelte';
  import { page } from '$app/state';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import { auth, endWithCaller } from '$lib/auth.svelte';
  import { aheadBehind } from '$lib/branches';
  import { compactionSummary, lastCompaction } from '$lib/compaction';
  import {
    branchesBySize,
    capped,
    indexText,
    inMemory,
    NOT_REPORTED,
    quotaUse,
    sizeText,
  } from '$lib/dataset-storage';
  import { fmtBytes, fmtCount, fmtInt, fmtTime } from '$lib/format';
  import { useCommands } from '$lib/launcher.svelte';
  import { poll, type PollRetry } from '$lib/poll';
  import { DatasetRead } from '$lib/read-state.svelte';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { Generation } from '$lib/supersede';
  import { lastTransfer, tieringSummary } from '$lib/tiering';
  import ConfirmDangerModal from '$components/ConfirmDangerModal.svelte';
  import Icon from '$components/Icon.svelte';
  import PageActions from '$components/PageActions.svelte';
  import ReadNotice from '$components/ReadNotice.svelte';
  import ServerAdminNotice from '$components/ServerAdminNotice.svelte';
  import TaskProgress from '$components/TaskProgress.svelte';
  import SourceStorePanel from '$components/sources/SourceStorePanel.svelte';

  // Compaction moves while the page is open, and its status is cheap. The sizes walk the
  // dataset's files, so they follow slowly, and at once when a new generation appears.
  const COMPACTION_POLL_MS = 5_000;
  const COMPACTION_IDLE_MS = 15_000;
  const COMPACTION_MAX_MS = 60_000;
  const SIZES_POLL_MS = 60_000;
  const SIZES_MAX_MS = 300_000;

  const urlDs = $derived(page.url.searchParams.get('ds'));
  const ds = $derived(urlDs ?? app.current);
  $effect(() => {
    if (urlDs && urlDs !== app.current && app.datasets.some((d) => d.name === urlDs))
      app.setDataset(urlDs);
  });

  const SIZES_STALE_MS = 2 * SIZES_MAX_MS;
  const stats = new DatasetRead<api.DatasetStats>(
    (name, signal, retry) => api.datasetStats(name, undefined, signal, retry),
    SIZES_STALE_MS,
  );
  const history = new DatasetRead<api.HistoryStatus>(api.history, SIZES_STALE_MS);
  const branches = new DatasetRead<api.BranchList>(api.branches, SIZES_STALE_MS);
  const compaction = new DatasetRead<api.CompactionStatus>(
    api.compactionStatus,
    2 * COMPACTION_MAX_MS,
  );
  const tiering = new DatasetRead<api.TieringStatus>(api.tieringStatus, 2 * COMPACTION_MAX_MS);
  const reads = [stats, history, branches, compaction, tiering];

  let now = $state(Date.now());
  const of = <T>(r: DatasetRead<T>) => (r.ds === ds ? r.data : null);
  const phaseOf = <T>(r: DatasetRead<T>) => (r.ds === ds ? r.phase(now) : 'loading');
  const s = $derived(of(stats));
  const h = $derived(of(history));
  const b = $derived(of(branches));
  const c = $derived(of(compaction));
  const t = $derived(of(tiering));

  const loadSizes = (name: string, retry?: PollRetry) =>
    Promise.all([stats.load(name, retry), history.load(name, retry), branches.load(name, retry)]);

  async function loadCompaction(name: string, retry?: PollRetry): Promise<boolean> {
    const before = compaction.ds === name ? compaction.data?.measures.generation : undefined;
    const next = await compaction.load(name, retry);
    if (!next) return false;
    if (before !== undefined && next.measures.generation !== before) void loadSizes(name);
    return next.state === 'running' || next.state === 'due' || next.state === 'deferred';
  }

  async function loadTiering(name: string, retry?: PollRetry): Promise<boolean> {
    const before = tiering.ds === name ? tiering.data?.tieredRanges : undefined;
    const next = await tiering.load(name, retry);
    if (!next) return false;
    // a moved range leaves the disk
    if (before !== undefined && next.tieredRanges !== before) void loadSizes(name);
    return next.state === 'running' || next.state === 'pending' || next.state === 'deferred';
  }

  onMount(() => {
    const tick = setInterval(() => (now = Date.now()), 1000);
    // a server that cannot say leaves the button on, and refuses the compaction itself
    api.cachedServerInfo().then(
      (info) => (readOnly = info.readOnly === true),
      () => {},
    );
    return () => clearInterval(tick);
  });

  $effect(() => {
    const name = ds;
    // a compaction asked for in an earlier view, even one of this dataset, is not this view's
    view.bump();
    task = null;
    asking = starting = false;
    startError = null;
    allBranches = allGenerations = false;
    if (!name) return;
    // the first reads start at once, and their state is no reason to start over
    const pollers = untrack(() => [
      poll((retry) => loadCompaction(name, retry), {
        interval: COMPACTION_POLL_MS,
        idle: COMPACTION_IDLE_MS,
        maxIdle: COMPACTION_MAX_MS,
      }),
      poll((retry) => loadTiering(name, retry), {
        interval: COMPACTION_POLL_MS,
        idle: COMPACTION_IDLE_MS,
        maxIdle: COMPACTION_MAX_MS,
      }),
      poll((retry) => loadSizes(name, retry).then(() => false), {
        interval: SIZES_POLL_MS,
        maxIdle: SIZES_MAX_MS,
      }),
    ]);
    return () => {
      view.bump();
      for (const p of pollers) p.stop();
      for (const r of reads) r.stop();
    };
  });

  function refresh() {
    if (!ds) return;
    void loadSizes(ds);
    void compaction.load(ds);
    void tiering.load(ds);
  }

  // --- compacting now -------------------------------------------------------------------
  /** One dataset shown once: a return to a dataset is a new view. */
  const view = new Generation();
  let readOnly = $state(false);
  let asking = $state(false);
  let starting = $state(false);
  let startError = $state<string | null>(null);
  let task = $state.raw<api.Task | null>(null);
  /** The id of the dataset that `task` compacts. */
  let taskOf = $state.raw<string | undefined>();
  const canCompact = $derived(auth.serverAdmin && !readOnly);

  /** Another dataset can take the name while the confirmation is open or on its way. */
  const datasetId = () => app.datasets.find((d) => d.name === ds)?.id;
  let askedId: string | undefined;
  function ask() {
    startError = null;
    askedId = datasetId();
    asking = true;
  }

  // the confirmation and the task belong to the caller who asked for them
  endWithCaller({
    open: () => asking,
    access: () => ({ ds: null, need: 'admin' }),
    may: () => datasetId() === askedId,
    end: () => (asking = false),
  });

  async function compact() {
    const name = ds;
    if (!name || starting || !canCompact) return;
    const shown = view.current;
    const current = () => view.isCurrent(shown) && name === ds;
    const id = askedId;
    // the dataset can be replaced under its name before the answer as well
    const same = () => current() && datasetId() === id;
    const lease = auth.lease(null, 'admin', () => same() && asking && !readOnly);
    if (!lease?.stands()) return;
    starting = true;
    startError = null;
    try {
      const started = await api.compact(name, lease.beforeSend);
      if (!lease.mine()) return;
      // the caller can also lose the grant before the answer, and then only learns that it runs
      if (!same() || auth.holder(null, 'admin') === null) {
        toasts.push('info', `Compaction of ${name} started`, `Task ${started.id}`);
        return;
      }
      task = started;
      taskOf = id;
      asking = false;
      void compaction.load(name);
    } catch (e) {
      if (same() && asking && canCompact) startError = api.errorMessage(e);
      else if (lease.mine()) toasts.error(`Could not compact ${name}`, e);
    } finally {
      if (current()) starting = false;
    }
  }

  // --- what the panels show ---------------------------------------------------------------
  const memory = $derived(inMemory(app.datasets.find((d) => d.name === ds)?.type, s));
  const quota = $derived(s ? quotaUse(s) : null);
  const summary = $derived(c ? compactionSummary(c) : null);
  const last = $derived(c ? lastCompaction(c) : null);
  const tierSummary = $derived(t ? tieringSummary(t) : null);
  const transfer = $derived(t ? lastTransfer(t) : null);
  let allBranches = $state(false);
  let allGenerations = $state(false);
  const branchRows = $derived(capped(branchesBySize(b?.branches ?? []), allBranches));
  const generationRows = $derived(capped([...(h?.generations ?? [])].reverse(), allGenerations));

  useCommands(() => [{ id: 'storage.refresh', label: 'Refresh storage', run: refresh }]);
</script>

<svelte:head><title>Storage | Sparkles</title></svelte:head>

{#snippet more(shown: number, hidden: number, all: () => void)}
  {#if hidden}
    <p class="note">
      Showing {fmtInt(shown)} of {fmtInt(shown + hidden)}.
      <button class="btn sm" onclick={all}>Show all</button>
    </p>
  {/if}
{/snippet}

<div class="page-container">
  <header class="page-head">
    <div>
      <h1>Storage</h1>
      <p class="muted">
        {#if ds}The files, generations and branches of <span class="mono">{ds}</span>.{:else}No
          dataset is chosen.{/if}
      </p>
    </div>
    <PageActions>
      {#if canCompact}
        <button class="btn" disabled={!ds || c?.state === 'running'} onclick={ask}
          ><Icon name="layers" size={14} /> Compact…</button
        >
      {/if}
      <button class="btn" data-primary onclick={refresh} disabled={!ds}>
        <Icon name="refresh" size={14} /> Refresh
      </button>
    </PageActions>
  </header>

  {#if !ds}
    {#if app.datasetsError}
      <div class="error-box" role="alert">
        <strong>Could not read the datasets.</strong>
        <span class="muted">{app.datasetsError}</span>
      </div>
    {:else}
      <p class="faint">
        {app.datasetsLoaded ? 'This server has no datasets.' : 'Loading the datasets…'}
      </p>
    {/if}
  {:else}
    {#if !readOnly}<ServerAdminNotice action="Compacting" />{/if}
    {#if task && taskOf === datasetId()}
      {#key task.id}<TaskProgress {task} onfinish={refresh} />{/key}
    {/if}

    <section class="panel" aria-labelledby="footprint-title">
      <div class="panel-head"><h2 id="footprint-title">Footprint</h2></div>
      <div class="panel-body body">
        <ReadNotice
          phase={phaseOf(stats)}
          what="the dataset’s sizes"
          error={stats.error}
          at={stats.at}
          busy={stats.loading}
          unsupported="This server does not report dataset sizes."
          onretry={() => ds && stats.load(ds)}
        />
        {#if s}
          {#if memory}
            <p>This dataset lives in memory and has no files.</p>
          {/if}
          <dl class="figures">
            {#if !memory}
              <div>
                <dt>On disk</dt>
                <dd>{quota?.used ?? NOT_REPORTED}</dd>
              </div>
              <div>
                <dt>Quota</dt>
                <dd>
                  {quota?.limit ?? NOT_REPORTED}
                  {#if quota?.share != null}
                    <span class="badge {quota.full ? 'danger' : quota.share >= 90 ? 'warn' : ''}"
                      >{quota.full ? 'Full' : `${quota.share}% used`}</span
                    >
                  {/if}
                </dd>
              </div>
              <div>
                <dt>Current index</dt>
                <dd>{sizeText(s.diskBytes)}</dd>
              </div>
            {/if}
            <div>
              <dt>Quads</dt>
              <dd>{fmtInt(s.quads)}</dd>
            </div>
            <div>
              <dt>Uncompacted changes</dt>
              <dd>{fmtInt(s.deltaInserts + s.deltaDeletes)}</dd>
            </div>
          </dl>
          {#if !memory}
            <p class="faint">
              On disk counts the whole dataset directory, with its branches and older generations.
            </p>
          {/if}
        {/if}
      </div>
    </section>

    <section class="panel" aria-labelledby="compaction-title">
      <div class="panel-head">
        <h2 id="compaction-title">Compaction</h2>
        {#if summary}<span class="badge" data-testid="compaction-state">{summary.label}</span>{/if}
      </div>
      <div class="panel-body body">
        <ReadNotice
          phase={phaseOf(compaction)}
          what="the compaction status"
          error={compaction.error}
          at={compaction.at}
          busy={compaction.loading}
          unsupported="This server does not report automatic compaction."
          onretry={() => ds && loadCompaction(ds)}
        />
        {#if c && summary}
          <p>
            Automatic compaction: {summary.detail}.
            {#if last}{last[0].toUpperCase() + last.slice(1)}.{/if}
          </p>
          {#if c.failures}
            <p class="bad">{fmtCount(c.failures, 'automatic compaction')} in a row failed.</p>
          {/if}
          <dl class="figures">
            <div>
              <dt>Generation</dt>
              <dd class="mono gen">{c.measures.generation}</dd>
            </div>
            <div>
              <dt>Delta</dt>
              <dd>{fmtBytes(c.measures.deltaBytes)}</dd>
            </div>
            <div>
              <dt>Write-ahead log</dt>
              <dd>{fmtBytes(c.measures.walBytes)}</dd>
            </div>
            <div>
              <dt>Automatic runs</dt>
              <dd>{fmtInt(c.automaticRuns)}</dd>
            </div>
          </dl>
        {/if}
      </div>
    </section>

    <section class="panel" aria-labelledby="tiering-title">
      <div class="panel-head">
        <h2 id="tiering-title">Segment tier</h2>
        {#if tierSummary}<span class="badge" data-testid="tiering-state">{tierSummary.label}</span
          >{/if}
      </div>
      <div class="panel-body body">
        <ReadNotice
          phase={phaseOf(tiering)}
          what="the segment tier"
          error={tiering.error}
          at={tiering.at}
          busy={tiering.loading}
          unsupported="This server does not report a segment tier."
          onretry={() => ds && loadTiering(ds)}
        />
        {#if t && tierSummary}
          <p>
            {tierSummary.detail[0]?.toUpperCase()}{tierSummary.detail.slice(1)}.
            {#if transfer}{transfer[0].toUpperCase() + transfer.slice(1)}.{/if}
          </p>
          {#if t.failures}
            <p class="bad">{fmtCount(t.failures, 'transfer')} in a row failed.</p>
          {/if}
          {#if t.configured && t.state !== 'blocked'}
            <dl class="figures">
              <div>
                <dt>In the bucket</dt>
                <dd>{fmtBytes(t.tieredBytes)}</dd>
              </div>
              <div>
                <dt>Still to move</dt>
                <dd>{fmtBytes(t.pendingBytes)}</dd>
              </div>
            </dl>
          {/if}
          {#if t.cache}
            <p class="faint">
              The cache of this server holds {fmtBytes(t.cache.usedBytes)} of its {fmtBytes(
                t.cache.capacityBytes,
              )} for all datasets, after {fmtCount(
                t.cache.fills,
                'download',
              )}{#if t.cache.failed}{' '}and
                {fmtCount(t.cache.failed, 'failed one')}{/if}.
            </p>
          {/if}
        {/if}
      </div>
    </section>

    <section class="panel" aria-labelledby="generations-title">
      <div class="panel-head">
        <h2 id="generations-title">Generations</h2>
        {#if h}<span class="count-badge">{fmtInt(h.generations.length)}</span>{/if}
      </div>
      {#if phaseOf(history) !== 'ready'}
        <div class="panel-body">
          <ReadNotice
            phase={phaseOf(history)}
            what="the generations"
            error={history.error}
            at={history.at}
            busy={history.loading}
            unsupported="This server does not report index generations."
            onretry={() => ds && history.load(ds)}
          />
        </div>
      {/if}
      {#if h}
        {#if h.generations.length}
          <div class="scroll-x">
            <table class="data">
              <thead>
                <tr>
                  <th>Generation</th><th>Commits</th><th class="num">Size</th><th>Kept for</th>
                </tr>
              </thead>
              <tbody>
                {#each generationRows.rows as g (g.name)}
                  <tr>
                    <td class="mono"
                      >{g.name}
                      {#if g.current}<span class="badge ok">current</span>{/if}</td
                    >
                    <td>{fmtInt(g.baseSeq)} to {fmtInt(g.endSeq)}</td>
                    <td class="num">{sizeText(g.bytes)}</td>
                    <td class="mono holds">{g.heldBy.join(', ') || '—'}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
          {@render more(generationRows.rows.length, generationRows.hidden, () => {
            allGenerations = true;
          })}
        {:else}
          <p class="panel-body faint">The server lists no generations.</p>
        {/if}
        <p class="note faint">
          Older generations take {sizeText(h.bytes)}.
          {#if h.changeLog === undefined}
            Change log: not reported.
          {:else if !h.changeLog?.enabled}
            The change log is off.
          {:else}
            The change log takes {fmtBytes(h.changeLog.bytes)} of its {fmtBytes(
              h.changeLog.maxBytes,
            )} cap.
          {/if}
        </p>
      {/if}
    </section>

    <section class="panel" aria-labelledby="branches-title">
      <div class="panel-head">
        <h2 id="branches-title">Branches</h2>
        {#if b}<span class="count-badge">{fmtInt(b.branches.length)}</span>{/if}
      </div>
      {#if phaseOf(branches) !== 'ready'}
        <div class="panel-body">
          <ReadNotice
            phase={phaseOf(branches)}
            what="the branches"
            error={branches.error}
            at={branches.at}
            busy={branches.loading}
            unsupported="This server does not report branches."
            onretry={() => ds && branches.load(ds)}
          />
        </div>
      {/if}
      {#if b}
        <div class="scroll-x">
          <table class="data">
            <thead>
              <tr>
                <th>Branch</th><th class="num">Head commit</th><th>Upstream</th>
                <th class="num">Own bytes</th><th class="num">Held bytes</th><th>Index files</th>
                <th>Generation</th>
              </tr>
            </thead>
            <tbody>
              {#each branchRows.rows as r (r.id)}
                {@const sized = !memory && !r.broken}
                <tr>
                  <td class="mono"
                    >{r.name}
                    {#if r.broken}<span class="badge danger">broken</span>{/if}</td
                  >
                  <td class="num" title={r.modified ? fmtTime(r.modified) : undefined}
                    >{fmtInt(r.head)}</td
                  >
                  <td
                    >{r.upstream && !r.broken
                      ? `${r.upstream}, ${aheadBehind(r)}`
                      : (r.upstream ?? '—')}</td
                  >
                  <td class="num"
                    >{memory
                      ? 'In memory'
                      : r.broken
                        ? 'Unknown'
                        : sizeText(r.storage?.ownBytes)}</td
                  >
                  <td class="num"
                    >{memory ? '—' : r.broken ? 'Unknown' : sizeText(r.storage?.heldBytes)}</td
                  >
                  <td>{sized || r.broken ? indexText(r) : '—'}</td>
                  <td class="mono">{r.storage?.generation || '—'}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        {@render more(branchRows.rows.length, branchRows.hidden, () => {
          allBranches = true;
        })}
        <p class="note faint">
          Own bytes are the files only that branch uses. Held bytes are older generations of its
          upstream that it keeps on disk. Several branches can hold the same one, so held bytes do
          not add up. Branches the caller may not read are not listed.
        </p>
      {/if}
    </section>
  {/if}
  {#if auth.serverAdmin && sourceCatalog.visible && sourceCatalog.admin}<SourceStorePanel />{/if}
</div>

<ConfirmDangerModal
  open={asking && canCompact}
  title="Compact this dataset?"
  confirmLabel="Compact"
  busy={starting}
  error={startError}
  onclose={() => (asking = false)}
  onconfirm={compact}
>
  <p>
    The server merges the uncompacted changes of <strong class="mono">{ds}</strong> into a new index generation.
    Reads and writes go on. The build needs free disk space for a second index and processor time, and
    the task can be cancelled.
  </p>
</ConfirmDangerModal>

<style>
  p {
    margin: 0;
  }
  .body {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  .gen {
    font-size: var(--fs-md);
  }
  .bad {
    color: var(--danger);
  }
  .scroll-x {
    overflow-x: auto;
  }
  .holds {
    overflow-wrap: anywhere;
    min-width: 12rem;
  }
  .note {
    padding: var(--sp-2) 14px;
    border-top: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
</style>
