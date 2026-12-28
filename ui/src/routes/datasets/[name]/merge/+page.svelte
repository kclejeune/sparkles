<script lang="ts">
  import { gateFailure, overrideRequest, type GateVerdict } from '$lib/merge-gate';
  import BranchGate from '$components/BranchGate.svelte';
  let showGate = $state(false);
  let gate = $state<GateVerdict>(),
    reason = $state('');
  let override = $state<ReturnType<typeof overrideRequest>>();
  // The merge page (docs/specs/F09-branches-and-merges.md §2.9): the merge base and the
  // counts of merging `source` into `target`, the changes as signed N-Quads lines, and
  // the conflicts grouped by graph and subject with a choice per row or per group. The
  // merge sends the heads the page showed as `expect`, so a branch that moved meanwhile
  // makes the page read the new state rather than merge changes nobody saw.
  //
  // The page is laid out as a summary, the conflicts, the changes and an actions bar
  // whose options section takes further ways of merging (a squash, a revert) as more
  // controls next to the message.
  import RevisionLinks from '$components/RevisionLinks.svelte';
  import PageActions from '$components/PageActions.svelte';
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { onDestroy, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import { LEVELS, principalKey } from '$lib/auth';
  import { auth } from '$lib/auth.svelte';
  import {
    MAIN,
    mergeChanges,
    onBranch,
    mergeCommands,
    ntShort,
    remainingConflicts,
  } from '$lib/branches';
  import { fmtInt } from '$lib/format';
  import {
    cellKey,
    choiceOf,
    graphHeading,
    groupConflicts,
    groupKey,
    reviewCoverage,
    noChoices,
    resolutionsOf,
    resultObjects,
    TAKES,
    unresolved,
    type Choices,
    type Take,
  } from '$lib/merge-page';
  import { branchAccess } from '$lib/workbench/access.svelte';
  import { releasesHref } from '$lib/release-board';
  import { LatestRun } from '$lib/supersede';
  import DiffLines from '$components/DiffLines.svelte';
  import GuardReportView from '$components/GuardReportView.svelte';
  import Icon from '$components/Icon.svelte';
  import EntailmentDiffView from '$components/EntailmentDiffView.svelte';
  import MergeConsequences from '$components/MergeConsequences.svelte';
  import { failureOf } from '$lib/consequences';

  /** Conflicts the page lists at most. */
  const CONFLICT_LIMIT = 1000;
  /** Changes the page lists at most. */
  const CHANGE_LIMIT = 500;
  let changeLimit = $state(CHANGE_LIMIT);
  let reviewed = $state(false);
  let moved = $state(false);
  let lastPair = '';

  const name = $derived(page.params.name ?? '');
  const source = $derived(page.url.searchParams.get('source')?.trim() ?? '');
  const target = $derived(page.url.searchParams.get('target')?.trim() || MAIN);
  const prefixes = $derived(app.prefixes(name));
  const datasetHref = (b: string) => {
    const path = resolve('/datasets/[name]', { name });
    return b === MAIN ? path : `${path}?branch=${encodeURIComponent(b)}`;
  };

  // `who` holds the grants on main, and those on another branch are read by its name
  const accessTo = (branch: () => string) =>
    branchAccess(
      () => name,
      () => (branch() === MAIN ? null : branch() || null),
      principalKey,
    );
  const sourceAccess = accessTo(() => source);
  const targetAccess = accessTo(() => target);
  /** Whether the grants on both branches are known, or could not be read. */
  const judged = $derived(sourceAccess.ready && targetAccess.ready);
  /** The caller and what they may do with the dataset and with both branches. */
  const grants = $derived(
    JSON.stringify([
      principalKey(auth.who),
      auth.who?.restricted?.[name] ?? null,
      LEVELS.filter((level) => auth.can(name, level)),
      ...[sourceAccess, targetAccess].map((a) => [
        a.ready,
        a.known,
        a.restricted,
        LEVELS.filter((level) => a.can(level)),
      ]),
    ]),
  );

  // --- the branches, for the source and target menus ------------------------------

  let branchList = $state<api.Branch[] | null>(null);
  $effect(() => {
    const ds = name;
    void grants;
    branchList = null;
    if (!ds || !auth.loaded) return;
    let current = true;
    api.branches(ds).then(
      (l) => {
        if (current) branchList = l.branches;
      },
      () => {},
    );
    return () => (current = false);
  });

  function choose(which: 'source' | 'target', value: string) {
    const q = new URLSearchParams(page.url.search);
    q.set(which, value);
    goto(`${resolve('/datasets/[name]/merge', { name })}?${q}`, { replace: true, reset: false });
  }

  let readOnly = $state(false);
  $effect(() => {
    api.cachedServerInfo().then(
      (s) => (readOnly = s?.readOnly === true),
      () => {},
    );
  });
  // the server asks for the whole of both branches, to read the one and to write the other
  const canMerge = $derived(
    !readOnly &&
      sourceAccess.can('read') &&
      !sourceAccess.restricted &&
      targetAccess.can('write') &&
      !targetAccess.restricted,
  );

  // --- the preview: base, counts and conflicts --------------------------------------

  let preview = $state<api.MergeOutcome | null>(null);
  let previewError = $state<string | null>(null);
  /** Why the last read of the comparison or of its changes failed. */
  let cause = $state.raw<unknown>(null);
  /** The control that opened the consequence drawer, while it is open. */
  let consequences = $state<{ opener: HTMLElement } | null>(null);
  let loading = $state(false);
  let includeReasoning = $state(false);
  let analysisProfile = $state('');
  let comparisonKey = '';
  let comparedBy = '';
  // the same caller read again compares nothing anew, unless they can no longer read
  const unreadable = (a: typeof sourceAccess) => a.known && (!a.can('read') || a.restricted);
  const comparer = $derived(
    JSON.stringify([principalKey(auth.who), unreadable(sourceAccess) || unreadable(targetAccess)]),
  );
  const comparing = () => `${name}\0${source}\0${target}\0${comparer}`;
  /** Why the page read the branches again. */
  let note = $state<string | null>(null);
  let choices = $state<Choices>(noChoices());
  let onConflict = $state<'fail' | 'ours' | 'theirs' | 'union'>('fail');
  let message = $state('');
  const runs = new LatestRun();
  onDestroy(() => runs.abortAll());

  async function load() {
    if (!name || !source) return;
    const owns = runs.claim('preview');
    loading = true;
    try {
      const p = await api.mergePreview(
        name,
        source,
        target,
        runs.signal('preview'),
        CONFLICT_LIMIT,
        { entailments: includeReasoning, profile: analysisProfile || undefined },
      );
      if (!owns()) return;
      preview = p;
      previewError = null;
      cause = null;
      const pair = JSON.stringify([name, source, target, p.source.seq, p.target.seq]);
      if (lastPair && lastPair !== pair) {
        choices = noChoices();
        onConflict = 'fail';
        moved = true;
      }
      lastPair = pair;
    } catch (e) {
      if (!owns()) return;
      preview = null;
      previewError = api.errorMessage(e);
      cause = e;
    } finally {
      if (owns()) loading = false;
    }
  }

  function compareAgain() {
    sourceAccess.retry();
    targetAccess.retry();
    void load();
  }

  $effect(() => {
    void name;
    void source;
    void target;
    void includeReasoning;
    void analysisProfile;
    // what was read under other grants may be hidden now
    void grants;
    const reads = judged;
    // a failed read of the caller says nothing about the grants
    if (!auth.loaded || auth.error !== null) return;
    // what one caller compared and chose is not the next one's
    const key = comparing();
    untrack(() => {
      preview = null;
      previewError = null;
      cause = null;
      dry = null;
      if (key !== comparisonKey) {
        runs.claim('merge');
        merging = false;
        message = '';
        lastPair = '';
        moved = false;
        changeLimit = CHANGE_LIMIT;
        choices = noChoices();
        onConflict = 'fail';
        note = null;
        refused = null;
        error = null;
      }
      // the drawer follows another comparison, and goes with the caller or their access
      if (comparer !== comparedBy) consequences = null;
      comparedBy = comparer;
      comparisonKey = key;
      if (reads) return void load();
      runs.claim('preview');
      loading = false;
    });
  });

  const cells = $derived(preview?.cells ?? []);
  const total = $derived(preview ? remainingConflicts(preview) : 0);
  const groups = $derived(groupConflicts(cells));
  const open = $derived(unresolved(cells, total, choices, onConflict));
  const coverage = $derived(reviewCoverage(cells, total, choices, onConflict));
  const resolutions = $derived(resolutionsOf(cells, choices));
  const expect = $derived(
    preview ? { source: preview.source.seq, target: preview.target.seq } : undefined,
  );

  function setGroup(key: string, take: Take | '') {
    const g = { ...choices.groups };
    if (take) g[key] = take;
    else delete g[key];
    // a group's choice replaces its rows' own
    const c = { ...choices.cells };
    for (const cell of cells)
      if (groupKey(cell.graph ?? null, cell.subject) === key) delete c[cellKey(cell)];
    choices = { groups: g, cells: c };
  }

  function setCell(cell: api.ConflictCell, take: Take) {
    choices = { ...choices, cells: { ...choices.cells, [cellKey(cell)]: take } };
  }

  /** The same choice for every listed conflict. */
  function chooseAll(take: Take) {
    const g: Record<string, Take> = {};
    for (const gr of groups) for (const s of gr.subjects) g[s.key] = take;
    choices = { groups: g, cells: {} };
  }

  // --- the changes: a dry run with the choices made so far ---------------------------

  let dry = $state<api.MergeDryRun | null>(null);
  let dryError = $state<string | null>(null);
  let dryLoading = $state(false);

  async function dryRun() {
    if (!preview || preview.upToDate) return;
    const owns = runs.claim('dry');
    dryLoading = true;
    try {
      const d = await api.mergeDryRun(
        name,
        {
          source,
          target,
          resolutions: resolutions.length ? resolutions : undefined,
          // conflicts without a choice keep the target's values in the list
          onConflict: onConflict !== 'fail' ? onConflict : open ? 'ours' : undefined,
          expect,
          ...override,
          changes: changeLimit,
          entailments: includeReasoning,
          profile: includeReasoning ? analysisProfile || undefined : undefined,
        },
        runs.signal('dry'),
      );
      if (!owns()) return;
      dry = d;
      dryError = null;
      cause = null;
    } catch (e) {
      if (!owns()) return;
      dry = null;
      gate = gateFailure(e);
      override = undefined;
      dryError = gate ? null : api.errorMessage(e);
      cause = gate ? null : e;
      if (e instanceof api.ApiError && e.code === 'head-moved') {
        note = 'A branch changed while you were reviewing. Check the new changes and choices.';
        void load();
      }
    } finally {
      if (owns()) dryLoading = false;
    }
  }

  // read the changes again a moment after the choices change
  $effect(() => {
    void preview;
    void resolutions;
    void changeLimit;
    reviewed = false;
    void onConflict;
    void includeReasoning;
    void analysisProfile;
    untrack(() => {
      // the run this replaces no longer owns the flag, and no other has to follow
      runs.claim('dry');
      dryLoading = false;
      override = undefined;
      gate = undefined;
      reason = '';
      dry = null;
      dryError = null;
      if (preview) cause = null;
    });
    if (!canMerge) return;
    const t = setTimeout(() => untrack(() => void dryRun()), 250);
    return () => clearTimeout(t);
  });

  /** Compute the reasoning changes under `profile`, again when nothing else changed. */
  function computeReasoning(profile: string) {
    if (includeReasoning && analysisProfile === profile) return void load();
    analysisProfile = profile;
    includeReasoning = true;
  }

  // --- merging ------------------------------------------------------------------------

  let merging = $state(false);
  let error = $state<string | null>(null);
  /** The target's validation refused the merge: its report. */
  let refused = $state<api.GuardReport | null>(null);

  const hidden = $derived(
    dry?.changes ? Math.max(0, dry.changes.total - dry.changes.quads.length) : 0,
  );
  const renew = $derived(moved || coverage.unseen > 0 || hidden > 0 || !!dry?.changes?.truncated);
  const ready = $derived(
    !!preview &&
      !preview.upToDate &&
      open === 0 &&
      !!dry?.changes &&
      (!renew || reviewed) &&
      !loading &&
      !merging &&
      canMerge &&
      sourceAccess.confirmed &&
      targetAccess.confirmed,
  );

  // a merged branch opens for the caller who merged it, once that caller is confirmed
  let arrival = $state.raw<{ href: string; due: () => boolean } | null>(null);
  $effect(() => {
    if (arrival === null || auth.caller === null) return;
    const { href, due } = arrival;
    arrival = null;
    if (due()) untrack(() => void goto(href));
  });

  async function merge() {
    // the page can name another comparison a moment before it shows it
    if (!preview || !ready || comparisonKey !== comparing()) return;
    const [ds, from, into] = [name, source, target];
    const owns = runs.claim('merge');
    const lease = auth.lease(ds, null, () => owns() && canMerge && comparisonKey === comparing());
    if (!lease) return;
    merging = true;
    error = null;
    refused = null;
    note = null;
    try {
      const r = await api.merge(
        ds,
        {
          source: from,
          target: into,
          resolutions: resolutions.length ? resolutions : undefined,
          onConflict: onConflict !== 'fail' ? onConflict : undefined,
          expect,
          ...override,
          message: message.trim() || undefined,
        },
        lease.beforeSend,
      );
      if (r.upToDate) {
        if (owns()) preview = r;
        return;
      }
      if (lease.mine())
        toasts.push(
          'success',
          `Merged ${from} into ${into}`,
          r.commit ? `commit ${r.commit.seq} · ${mergeChanges(r)}` : mergeChanges(r),
        );
      if (owns()) arrival = { href: datasetHref(into), due: () => owns() && lease.mine() };
    } catch (e) {
      if (!owns()) {
        if (lease.mine()) toasts.error(`Could not merge ${from} into ${into}`, e);
      } else if (e instanceof api.ApiError && e.code === 'head-moved') {
        note = `${source} or ${target} changed while you were reviewing. Check the conflicts and changes again, then merge.`;
        void load();
      } else if (gateFailure(e)) {
        gate = gateFailure(e);
        override = undefined;
        dry = null;
        reason = '';
      } else if (e instanceof api.ApiError && e.status === 422 && e.body?.validation) {
        refused = (e.body?.validation as api.GuardReport | undefined) ?? {};
        error = api.errorMessage(e);
      } else if (e instanceof api.ApiError && e.code === 'merge-conflict' && e.body) {
        note = 'Some conflicts are still open. The list has been refreshed.';
        void load();
      } else error = api.errorMessage(e);
    } finally {
      if (owns()) merging = false;
    }
  }

  const commands = $derived(
    mergeCommands({ server: location.origin, dataset: name, source, target }),
  );
  const branchNames = $derived(branchList?.map((b) => b.name) ?? []);
</script>

<svelte:head><title>Merge {source} into {target} | Sparkles</title></svelte:head>

<div class="page page-container">
  <header class="page-head">
    <nav class="breadcrumbs" aria-label="Breadcrumbs">
      <a href={resolve('/datasets')}>Datasets</a><Icon name="chevron" size={12} /><a
        href={resolve('/datasets/[name]', { name })}>{name}</a
      ><Icon name="chevron" size={12} /><span aria-current="page">Merge</span>
    </nav>
    <h1>Merge {source || 'a branch'} into {target}</h1>
    <PageActions>
      <button
        class="btn"
        disabled={!source}
        aria-haspopup="dialog"
        onclick={(e) => (consequences = { opener: e.currentTarget })}
      >
        <Icon name="layers" size={14} /> Consequences
      </button>
      {#if source}
        <a class="btn" href={releasesHref(resolve('/datasets/[name]', { name }), source, target)}
          ><Icon name="table" size={14} /> Release board</a
        >
      {/if}
      <button
        class="btn"
        data-primary
        onclick={compareAgain}
        disabled={loading}
        aria-label="Compare again"
      >
        {#if loading}<span class="spinner"></span>{:else}<Icon name="refresh" size={14} />{/if} Compare
        again
      </button>
    </PageActions>
  </header>
  <div class="page-context">
    <label class="form-row">
      Source
      <select
        class="select mono"
        aria-label="Source branch"
        value={source}
        onchange={(e) => choose('source', e.currentTarget.value)}
      >
        {#if !branchNames.includes(source)}<option value={source}>{source || '—'}</option>{/if}
        {#each branchNames as b (b)}<option value={b} disabled={b === target}>{b}</option>{/each}
      </select>
    </label>
    <label class="form-row">
      Target
      <select
        class="select mono"
        aria-label="Target branch"
        value={target}
        onchange={(e) => choose('target', e.currentTarget.value)}
      >
        {#if !branchNames.includes(target)}<option value={target}>{target}</option>{/if}
        {#each branchNames as b (b)}<option value={b} disabled={b === source}>{b}</option>{/each}
      </select>
    </label>
    <label class="form-row"
      ><input type="checkbox" bind:checked={includeReasoning} /> Include reasoning changes</label
    >
    {#if includeReasoning}<label class="form-row"
        >Program <select class="select" bind:value={analysisProfile}
          ><option value="">Recorded target program</option><option value="rdfs-simple"
            >RDFS simple</option
          ><option value="rdfs">RDFS</option><option value="owl-rl">OWL 2 RL</option></select
        ></label
      >{/if}
  </div>

  {#if !source}
    <p class="faint">Choose the branch to merge.</p>
  {:else if previewError}
    <div class="error-box">
      <strong>Could not compare {source} with {target}.</strong>
      <span class="muted">{previewError}</span>
    </div>
  {:else if !preview}
    <p class="faint row"><span class="spinner"></span> Comparing the branches…</p>
  {:else}
    {@const p = preview}
    {#if note}<p class="moved" role="status"><Icon name="info" size={13} /> {note}</p>{/if}

    <section class="panel" aria-labelledby="summary-title">
      <div class="panel-head"><h2 id="summary-title">Summary</h2></div>
      <div class="panel-body">
        {#if p.upToDate}
          <p class="uptodate">
            <Icon name="check" size={14} />
            {target} already has every change of {source}. There is nothing to merge.
          </p>
        {/if}
        <dl class="facts">
          <div>
            <dt>Source</dt>
            <dd class="mono">
              {p.source.branch}@{p.source.seq}
              <RevisionLinks ds={name} branch={p.source.branch} seq={p.source.seq} />
            </dd>
          </div>
          <div>
            <dt>Target</dt>
            <dd class="mono">
              {p.target.branch}@{p.target.seq}
              <RevisionLinks ds={name} branch={p.target.branch} seq={p.target.seq} />
            </dd>
          </div>
          <div>
            <dt>Merge base</dt>
            <dd class="mono">
              {#if p.base}{p.base.branch}@{p.base.seq}
                <RevisionLinks ds={name} branch={p.base.branch} seq={p.base.seq} />{:else}none{/if}
            </dd>
          </div>
          <div>
            <dt>Changes</dt>
            <dd class="mono">{mergeChanges(dry?.merge ?? p)}</dd>
          </div>
          <div>
            <dt>Conflicts</dt>
            <dd>
              {fmtInt(total)}{#if total}<span class="faint"
                  >, {fmtInt(coverage.visible)} visible, {fmtInt(coverage.unseen)} unseen, {fmtInt(
                    coverage.decided,
                  )} decided, {fmtInt(coverage.covered)} covered by the rule</span
                >{/if}
            </dd>
          </div>
        </dl>
        {#if p.fastForward && !total && !p.upToDate}
          <p class="faint">
            {target} has not changed since {source} started, so this is a fast-forward.
          </p>
        {/if}
      </div>
    </section>

    {#if includeReasoning}
      {@const diff =
        dry?.entailments ??
        (resolutions.length === 0 && onConflict === 'fail' ? p.entailments : undefined)}
      <section class="panel" aria-label="Merge reasoning changes">
        <div class="panel-head"><h2>Reasoning changes</h2></div>
        <div class="panel-body">
          {#if diff}
            {#if open > 0 && dry?.entailments}<p class="faint">
                This preview keeps the target's values for conflicts that have no choice.
              </p>{/if}
            <EntailmentDiffView {prefixes} {diff} />
          {:else if loading || dryLoading}<p class="faint">Computing reasoning changes…</p>
          {:else}<p class="faint">
              {dry?.entailmentsUnavailable ??
                p.entailmentsUnavailable ??
                dryError ??
                'Resolve the merge conflicts to compute reasoning changes.'}
            </p>{/if}
        </div>
      </section>
    {/if}

    {#if total}
      <section class="panel conflicts" aria-labelledby="conflicts-title">
        <div class="panel-head">
          <h2 id="conflicts-title">Conflicts</h2>
          <span class="badge danger">{fmtInt(total)}</span>
          <span class="spacer"></span>
          <span class="faint">Take for all:</span>
          {#each TAKES as t (t.take)}
            <button class="btn ghost sm" title={t.title} onclick={() => chooseAll(t.take)}
              >{t.label}</button
            >
          {/each}
        </div>
        <p class="lead">
          Both branches changed these values differently. Choose a side for each row, or for a
          subject's rows at once. <strong>Ours</strong> is {target}, and
          <strong>theirs</strong> is {source}.
        </p>
        <div class="cells">
          <table class="data">
            <thead>
              <tr>
                <th>Predicate</th>
                <th>Base</th>
                <th>Ours <span class="faint mono">({target})</span></th>
                <th>Theirs <span class="faint mono">({source})</span></th>
                <th>Take</th>
              </tr>
            </thead>
            {#each groups as g (g.graph ?? '')}
              <tbody>
                <tr class="graph-row">
                  <th colspan="5" scope="rowgroup">
                    {graphHeading(g.graph, prefixes)}
                    <span class="faint">· {fmtInt(g.count)} conflict{g.count === 1 ? '' : 's'}</span
                    >
                  </th>
                </tr>
                {#each g.subjects as s (s.key)}
                  <tr class="subject-row">
                    <th colspan="4" scope="rowgroup" class="mono">{ntShort(s.subject, prefixes)}</th
                    >
                    <td>
                      <select
                        class="select sm"
                        aria-label="Take for {ntShort(s.subject, prefixes)}"
                        value={choices.groups[s.key] ?? ''}
                        onchange={(e) => setGroup(s.key, e.currentTarget.value as Take | '')}
                      >
                        <option value="">Per row</option>
                        {#each TAKES as t (t.take)}<option value={t.take}>{t.label}</option>{/each}
                      </select>
                    </td>
                  </tr>
                  {#each s.cells as c (cellKey(c))}
                    {@const take = choiceOf(c, choices)}
                    {@const result = resultObjects(c, take)}
                    <tr class="cell" class:open={!take}>
                      <td class="mono pred">{c.predicate ? ntShort(c.predicate, prefixes) : '—'}</td
                      >
                      {#each [c.base, c.ours, c.theirs] as side, j (j)}
                        <td
                          class="mono"
                          class:taken={(take === 'base' && j === 0) ||
                            (take === 'ours' && j === 1) ||
                            (take === 'theirs' && j === 2) ||
                            (take === 'union' && j > 0)}
                          >{#each side as o, k (k)}<div>{ntShort(o, prefixes)}</div>{:else}<span
                              class="faint">none</span
                            >{/each}</td
                        >
                      {/each}
                      <td>
                        <div
                          class="takes"
                          role="radiogroup"
                          aria-label="Take for {ntShort(c.subject, prefixes)} {c.predicate
                            ? ntShort(c.predicate, prefixes)
                            : ''}"
                        >
                          {#each TAKES as t (t.take)}
                            <button
                              class="take"
                              role="radio"
                              aria-checked={take === t.take}
                              title={t.title}
                              onclick={() => setCell(c, t.take)}>{t.label}</button
                            >
                          {/each}
                        </div>
                        {#if result}
                          <div class="faint result" title="The values after the merge">
                            → {result.length
                              ? result.map((o) => ntShort(o, prefixes)).join(', ')
                              : 'none'}
                          </div>
                        {/if}
                      </td>
                    </tr>
                  {/each}
                {/each}
              </tbody>
            {/each}
          </table>
        </div>
        {#if cells.length < total}
          <p class="lead faint">
            Showing {fmtInt(cells.length)} of {fmtInt(total)} conflicts. Choose a rule for the rest below.
          </p>
        {/if}
        <div class="rule">
          <label>
            <span>Every conflict without a choice</span>
            <select class="select sm" aria-label="Every other conflict" bind:value={onConflict}>
              <option value="fail">stays open</option>
              <option value="ours">takes ours</option>
              <option value="theirs">takes theirs</option>
              <option value="union">keeps both</option>
            </select>
          </label>
          {#if open}
            <span class="warn-text" role="status"
              >{fmtInt(open)} conflict{open === 1 ? '' : 's'} still open</span
            >
          {:else}
            <span class="ok-text" role="status"
              ><Icon name="check" size={13} />
              {coverage.covered
                ? 'The rule resolves the remaining conflicts'
                : 'Every conflict has a choice'}</span
            >
          {/if}
        </div>
      </section>
    {/if}

    <details class="panel" bind:open={showGate}>
      <summary>Merge gate · {target}</summary>
      {#key JSON.stringify([name, target, p.target.seq])}{#if showGate}<BranchGate
            {name}
            branch={target}
          />{/if}{/key}
    </details>
    {#if !p.upToDate}
      <section class="panel" aria-labelledby="changes-title">
        <div class="panel-head">
          <h2 id="changes-title">Changes</h2>
          {#if dry?.changes}<span class="badge">{fmtInt(dry.changes.total)}</span>{/if}
          {#if dryLoading}<span class="spinner"></span>{/if}
        </div>
        <div class="panel-body changes">
          {#if gate}
            <div class="refused" role="alert">
              <strong>Merge gate refused this candidate.</strong>
              {#each gate.suites as suite}
                <p>
                  {suite.suite} · {suite.error ||
                    (suite.passed ? 'passed' : suite.blocked.join(', '))}
                </p>
              {/each}
              {#if targetAccess.can('admin') && overrideRequest(gate, 'check', source, target, expect)}
                {#if override}
                  <p>Override pending review · {override.gateOverride.reason}</p>
                  <button
                    class="btn sm"
                    disabled={dryLoading || merging}
                    onclick={() => {
                      override = undefined;
                      dry = null;
                      void dryRun();
                    }}>Remove override</button
                  >
                {:else}
                  <label
                    >Reason for overriding all listed blocking checks
                    <input class="input" bind:value={reason} /></label
                  >
                  <button
                    class="btn sm"
                    disabled={!reason.trim() || dryLoading || merging || !!open}
                    onclick={() => {
                      if (!gate) return;
                      override = overrideRequest(gate, reason, source, target, expect);
                      dry = null;
                      if (override) void dryRun();
                    }}>Preview override</button
                  >
                {/if}
              {:else}<p>Resolve the blocking checks before merging.</p>{/if}
            </div>
          {/if}
          {#if !canMerge}
            <p class="faint">
              You need write access to {target} to see what the merge changes.
            </p>
          {:else if dryError}
            <div class="error-box">
              <strong>Could not compute the changes.</strong>
              <span class="muted">{dryError}</span>
            </div>
          {:else if dry}
            {#if open && onConflict === 'fail'}
              <p class="faint">This list keeps {target}'s values for conflicts without a choice.</p>
            {/if}
            {#if dry.outcome === 'rejected' && dry.validation}
              <div class="refused" role="alert">
                <p>
                  <Icon name="alert" size={14} />
                  <strong>{target}'s validation would refuse this result.</strong>
                </p>
                <GuardReportView report={dry.validation} {prefixes} />
              </div>
            {/if}
            {#if dry.changes?.quads.length}
              <DiffLines
                quads={dry.changes.quads}
                total={dry.changes.total}
                label="Changes of the merge"
                maxHeight={360}
                at={'commit:' + p.target.seq}
                ds={onBranch(name, target)}
              />
            {:else if !dry.changes}
              <p role="alert">
                The server did not supply a change list. Refresh the preview before merging.
              </p>
            {:else if !dry.changes.total}
              <p class="faint">The merge changes no quads.</p>
            {/if}
            {#if hidden}
              <p>
                {fmtInt(hidden)} changes are unseen.
                {#if changeLimit < 10000}<button
                    class="btn sm"
                    onclick={() => (changeLimit = Math.min(10000, changeLimit + CHANGE_LIMIT))}
                    >Load more changes</button
                  >{/if}
              </p>
            {/if}
            {#if renew && dry.changes && !open}
              <label
                ><input type="checkbox" bind:checked={reviewed} /> I reviewed the current heads and
                accept {fmtInt(hidden)} unseen changes and {fmtInt(coverage.unseen)} unseen conflicts.</label
              >
            {/if}
          {:else if !gate || dryLoading}
            <p class="faint row"><span class="spinner"></span> Computing the changes…</p>
          {/if}
        </div>
      </section>

      <section class="panel actions" aria-label="Merge">
        <div class="panel-body">
          {#if refused}
            <div class="refused" role="alert">
              <p>
                <Icon name="alert" size={14} />
                <strong>{target}'s validation refused the merge. Nothing was written.</strong>
              </p>
              <GuardReportView report={refused} {prefixes} />
            </div>
          {:else if error}
            <div class="error-box" role="alert">
              <strong>Could not merge.</strong>
              <span class="muted">{error}</span>
            </div>
          {/if}
          <!-- the ways of merging: squash and revert controls join the message here -->
          <div class="options">
            <label class="message">
              <span class="faint">Message</span>
              <input
                class="input sm"
                placeholder="merge {source} (commit {p.source.seq}) into {target}"
                bind:value={message}
              />
            </label>
          </div>
          <div class="buttons">
            <a class="btn ghost" href={datasetHref(target)}>Cancel</a>
            <button class="btn primary" onclick={merge} disabled={!ready}>
              {#if merging}<span class="spinner"></span>{:else}<Icon name="merge" size={14} />{/if}
              {override ? 'Override and merge' : 'Merge'} into {target}
            </button>
          </div>
          {#if !canMerge}
            <p class="faint">You need write access to {target} to merge into it.</p>
          {:else if open}
            <p class="faint">Choose a side for every conflict to merge.</p>
          {/if}
          {#if total}
            <details class="cli">
              <summary class="faint">Command line equivalent</summary>
              {#each commands as cmd (cmd)}<pre class="mono">{cmd}</pre>{/each}
            </details>
          {/if}
        </div>
      </section>
    {/if}
  {/if}
  {#if consequences && source}
    <MergeConsequences
      {name}
      {source}
      {target}
      {preview}
      {dry}
      busy={loading ||
        dryLoading ||
        (canMerge && !!preview && !preview.upToDate && !dry && !dryError && !gate)}
      failure={cause ? failureOf(cause) : null}
      {gate}
      open={onConflict === 'fail' ? open : 0}
      decided={resolutions.length > 0 || onConflict !== 'fail'}
      {includeReasoning}
      profile={analysisProfile}
      {canMerge}
      {prefixes}
      opener={consequences.opener}
      oncompute={computeReasoning}
      onmore={changeLimit < 10000
        ? () => (changeLimit = Math.min(10000, changeLimit + CHANGE_LIMIT))
        : undefined}
      onrefresh={load}
      onclose={() => (consequences = null)}
    />
  {/if}
</div>

<style>
  .page-context .select {
    max-width: 200px;
  }
  .moved {
    display: flex;
    align-items: flex-start;
    gap: 6px;
    margin: 0;
    color: var(--warn);
    font-size: var(--fs-sm);
  }
  .uptodate {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0 0 8px;
    color: var(--ok);
  }
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 28px;
    margin: 0;
    font-size: var(--fs-sm);
  }
  .facts dt {
    color: var(--text-2);
    font-size: var(--fs-xs);
  }
  .facts dd {
    margin: 2px 0 0;
  }
  .panel-body > p {
    margin: 8px 0 0;
    font-size: var(--fs-sm);
  }
  .lead {
    margin: 0;
    padding: 8px 14px;
    font-size: var(--fs-sm);
    border-top: 1px solid var(--border);
  }
  .cells {
    overflow: auto;
    max-height: 560px;
    border-top: 1px solid var(--border);
  }
  .cells table {
    font-size: 12px;
  }
  .cells td {
    vertical-align: top;
    overflow-wrap: anywhere;
    min-width: 90px;
  }
  .graph-row th {
    background: var(--surface-2);
    text-align: left;
    font-weight: 600;
  }
  .subject-row th {
    text-align: left;
    font-weight: 600;
    color: var(--iri);
  }
  .subject-row td {
    min-width: 0;
  }
  .cell .pred {
    padding-left: 22px;
  }
  .cell.open .pred {
    box-shadow: inset 3px 0 0 var(--warn);
  }
  td.taken {
    background: var(--ok-soft);
  }
  .takes {
    display: inline-flex;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    overflow: hidden;
  }
  .take {
    all: unset;
    cursor: pointer;
    padding: 2px 7px;
    font-size: 11.5px;
    color: var(--text-2);
  }
  .take + .take {
    border-left: 1px solid var(--border);
  }
  .take[aria-checked='true'] {
    background: var(--iri);
    color: var(--surface);
  }
  .take:focus-visible {
    box-shadow: var(--focus);
  }
  .result {
    margin-top: 3px;
    font-size: 11px;
  }
  .rule {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 16px;
    padding: 10px 14px;
    border-top: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .rule label {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .warn-text {
    color: var(--warn);
  }
  .ok-text {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    color: var(--ok);
  }
  .changes {
    display: grid;
    gap: 8px;
    font-size: var(--fs-sm);
  }
  .changes p {
    margin: 0;
  }
  .refused {
    display: grid;
    gap: 8px;
    padding: 10px 12px;
    border: 1px solid color-mix(in srgb, var(--danger) 40%, transparent);
    border-radius: var(--r);
    background: var(--danger-soft);
    font-size: var(--fs-sm);
  }
  .refused > p {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0;
    color: var(--danger);
  }
  .actions .panel-body {
    display: grid;
    gap: 10px;
  }
  .options {
    display: flex;
    flex-wrap: wrap;
    gap: 8px 16px;
    align-items: flex-end;
  }
  .message {
    display: grid;
    gap: 3px;
    flex: 1 1 280px;
    font-size: var(--fs-sm);
  }
  .buttons {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    justify-content: flex-end;
  }
  .actions p {
    margin: 0;
    font-size: var(--fs-sm);
  }
  .cli summary {
    cursor: pointer;
    font-size: var(--fs-sm);
  }
  .cli pre {
    margin: 6px 0 0;
    padding: 6px 8px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    font-size: 11.5px;
    background: var(--surface-2);
    border-radius: var(--r);
  }
  @media (max-width: 760px) {
    .page {
      padding: 14px 16px 32px;
    }
  }
</style>
