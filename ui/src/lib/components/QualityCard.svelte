<script lang="ts">
  // The Quality card (docs/specs/U07-data-quality-and-schema-diagram.md §2.1): how the
  // results of write-time validation changed over the commits, the commits that introduced
  // many of them, and the current results with their introducing commits.
  import { onMount, untrack } from 'svelte';
  import { resolve } from '$app/paths';
  import * as api from '$lib/api';
  import { app, toasts } from '$lib/app.svelte';
  import { followTask, isActive } from '$lib/backups';
  import { exploreQuery, onBranch } from '$lib/branches';
  import { fmtCommitTime } from '$lib/commits';
  import { fmtInt } from '$lib/format';
  import { poll } from '$lib/poll';
  import {
    byline,
    changeText,
    countsOf,
    describePoint,
    drawnSeverities,
    foundCommits,
    gapSpans,
    groupConstraint,
    hasTimes,
    introducedGroups,
    introducedText,
    isTask,
    jumps,
    nearest,
    noResults,
    pastText,
    qualityPoints,
    severityName,
    stepPath,
    summary,
    xScale,
    type Axis,
    type Found,
  } from '$lib/quality';
  import { displayIri, type PrefixMap } from '$lib/rdf';
  import { isAbort, LatestRun } from '$lib/supersede';
  import { fromShacl, fromShex, type VResult } from '$lib/validation-overlay';
  import Icon from './Icon.svelte';
  import TaskProgress from './TaskProgress.svelte';
  import TermView from './TermView.svelte';

  let {
    name,
    branch = null,
    prefixes,
    refreshKey = 0,
    at = null,
    canEdit = false,
  }: {
    name: string;
    /** The branch to show (null: `main`). */
    branch?: string | null;
    prefixes: PrefixMap;
    /** Bump to reload (data or the guard changed). */
    refreshKey?: number;
    /** The commit the page reads, marked on the chart (null: the head). */
    at?: number | null;
    canEdit?: boolean;
  } = $props();

  const target = $derived(onBranch(name, branch));

  type Language = 'shacl' | 'shex';
  type Loaded = {
    target: string;
    timeline: api.ValidationTimeline;
    /** Null when the record does not have the shown commit. */
    results: api.ValidationResults | null;
    /** The guards that may keep a record, with their modes. */
    guards: { language: Language; mode: string }[];
  };
  let loaded = $state.raw<Loaded | null>(null);
  let failure = $state<{ target: string; message: string } | null>(null);
  const view = $derived(loaded?.target === target ? loaded : null);
  const error = $derived(failure?.target === target ? failure.message : null);

  let picked = $state<Language | null>(null);
  const RANGES = [500, 2000, 10000];
  let range = $state(RANGES[0]);
  let axis = $state<Axis>('commit');
  let asTable = $state(false);

  const runs = new LatestRun();
  /** The opened group and the searches, which belong to the results on screen. */
  const reads = new LatestRun();

  async function load() {
    const owns = runs.claim('load');
    const signal = runs.signal('load');
    const ds = target;
    try {
      const [guard, timeline] = await Promise.all([
        api.writeValidation(ds, signal),
        api.validationTimeline(ds, { limit: range, language: picked ?? undefined, signal }),
      ]);
      const guards =
        guard?.language === 'combined'
          ? guard.config.guards.map((g) => ({
              language: g.language ?? ('shacl' as const),
              mode: g.mode,
              record: g.record !== false,
            }))
          : guard
            ? [{ language: guard.language, mode: guard.config.mode, record: true }]
            : [];
      const results = await api
        .validationResults(ds, {
          at: at == null ? undefined : `commit:${at}`,
          language: timeline.language,
          signal,
        })
        .catch((e) => {
          if (e instanceof api.ApiError && e.status === 404) return null;
          throw e;
        });
      if (!owns()) return;
      const open = opened?.key;
      retire();
      loaded = { target: ds, timeline, results, guards: guards.filter((g) => g.record) };
      failure = null;
      // a group stays open over a reload, with the results of the new state
      const again = results?.truncated ? null : results?.groups.find((g) => groupKey(g) === open);
      if (again) void show(again);
    } catch (e) {
      if (!owns() || isAbort(e)) return;
      retire();
      loaded = null;
      // no record, no access to every graph, or a server without one: no card
      const absent = e instanceof api.ApiError && [403, 404, 501].includes(e.status);
      failure = absent ? null : { target: ds, message: api.errorMessage(e) };
    }
  }

  /** Drop what was read about the results on screen, and stop the reads still under way. */
  function retire() {
    reads.abortAll();
    opened = null;
    found = {};
  }

  $effect(() => {
    void target;
    void refreshKey;
    void range;
    void picked;
    void at;
    untrack(() => {
      retire();
      void load();
    });
  });
  // a language of one dataset's guard is not a choice for the next
  $effect(() => {
    void target;
    picked = null;
    backfilling = null;
  });

  let panel = $state<HTMLElement>();
  const stamp = (t: api.ValidationTimeline) => {
    // a new configuration can add an entry for the same commit
    const e = t.entries.at(-1);
    const last = [e?.commit, e?.reconfigured, e?.bySeverity];
    return JSON.stringify([t.head, t.current, t.firstCommit, t.recordedFrom, last]);
  };
  onMount(() => {
    // other clients write too: ask for the last entry, and reload once it moved
    const p = poll(
      async (retry) => {
        const now = view;
        if (!now) return false;
        const t = await api.validationTimeline(target, {
          limit: 1,
          language: now.timeline.language,
          retry,
        });
        if (view !== now || stamp(t) === stamp(now.timeline)) return false;
        await load();
        return true;
      },
      {
        interval: 10_000,
        maxIdle: 120_000,
        when: () => view !== null,
        target: () => panel,
        immediate: false,
      },
    );
    return () => {
      p.stop();
      runs.abortAll();
      reads.abortAll();
    };
  });

  // --- the chart ------------------------------------------------------------------------
  const BAND = 36;
  const GAP = 14;
  const TOP = 16;
  const timeline = $derived(view?.timeline ?? null);
  const language = $derived<Language>(timeline?.language ?? 'shacl');
  const points = $derived(qualityPoints(timeline?.entries ?? []));
  const drawn = $derived(drawnSeverities(points, language));
  const timed = $derived(hasTimes(points));
  const by = $derived<Axis>(timed ? axis : 'commit');
  let width = $state(0);
  const last = $derived(points[points.length - 1]);
  // the last state holds up to the head
  const end = $derived(
    timeline && last
      ? { commit: timeline.current ? timeline.head : last.commit, time: last.time }
      : undefined,
  );
  const x = $derived(xScale(points, by, width, end));
  const tall = $derived(TOP + drawn.length * (BAND + GAP));
  const series = $derived(
    drawn.map((severity, i) => {
      const max = Math.max(0, ...points.map((p) => p.counts?.[severity] ?? 0));
      const now = [...points].reverse().find((p) => p.counts)?.counts?.[severity] ?? 0;
      const d = stepPath(points, severity, x, BAND, max, width, !!timeline?.current);
      return { severity, max, now, d, top: TOP + i * (BAND + GAP) };
    }),
  );
  const spans = $derived(gapSpans(points, x, width, !!timeline?.current));
  const marked = $derived(jumps(points));
  const cursorAt = $derived(
    at != null && points.length && at >= points[0].commit && by === 'commit'
      ? x({ commit: at, time: null })
      : null,
  );

  let focus = $state<number | null>(null);
  const active = $derived(
    focus != null ? (points[Math.min(focus, points.length - 1)] ?? null) : null,
  );

  function point(e: PointerEvent) {
    const left = (e.currentTarget as HTMLElement).getBoundingClientRect().left;
    if (points.length) focus = nearest(points, x, e.clientX - left);
  }
  function key(e: KeyboardEvent) {
    const n = points.length;
    if (!n) return;
    const i = Math.min(focus ?? n - 1, n - 1);
    const to = {
      ArrowLeft: i - 1,
      ArrowDown: i - 1,
      ArrowRight: i + 1,
      ArrowUp: i + 1,
      PageUp: i + 10,
      PageDown: i - 10,
      Home: 0,
      End: n - 1,
    }[e.key];
    if (to === undefined) return;
    e.preventDefault();
    focus = Math.min(Math.max(to, 0), n - 1);
  }

  // --- results by group -------------------------------------------------------------------
  const iri = (s: string) => (s ? displayIri(s, prefixes) : '(anonymous shape)');
  const groupKey = (g: api.ValidationGroup) => `${g.shape}\n${g.component}\n${g.path ?? ''}`;
  const groupText = (g: api.ValidationGroup) =>
    [iri(g.shape), groupConstraint(g, language), g.path ? iri(g.path) : '']
      .filter(Boolean)
      .join(' ');
  const LISTED = 100;
  /** A group's introducing commits shown before "and N more". */
  const COMMITS = 3;

  type Row = { r: VResult; since: number | null; after?: number; alike: number };
  type Open = { key: string; rows: Row[]; total: number };
  let opened = $state<{ key: string; open: Open | null; error?: string } | null>(null);

  function toggle(g: api.RecordedGroup) {
    if (opened?.key === groupKey(g)) {
      // stops a read of the group that is still under way
      reads.claim('group');
      opened = null;
    } else void show(g);
  }

  async function show(g: api.RecordedGroup) {
    const shown = view;
    if (!shown?.results) return;
    const k = groupKey(g);
    const owns = reads.claim('group');
    opened = { key: k, open: null };
    try {
      const { language } = shown.timeline;
      const r = await api.validationResults(shown.target, {
        // the state on screen, which later writes do not change
        at: `commit:${shown.results.commit}`,
        group: g,
        limit: LISTED,
        language,
        signal: reads.signal('group'),
      });
      if (!owns() || view !== shown) return;
      const rows = (r.results ?? []).flatMap((x) =>
        (language === 'shex'
          ? fromShex(x.result as api.ShexResult)
          : [fromShacl(x.result as api.ShaclResult)]
        ).map((r) => ({
          r,
          since: x.introducedIn,
          after: x.introducedAfter,
          alike: x.count - 1,
        })),
      );
      opened = { key: k, open: { key: k, rows, total: r.total ?? rows.length } };
    } catch (e) {
      if (owns() && view === shown && !isAbort(e))
        opened = { key: k, open: null, error: api.errorMessage(e) };
    }
  }

  const historyHref = (commit: number) => {
    const q = new URLSearchParams({ ...(branch ? { branch } : {}), commit: String(commit) });
    return `${resolve('/datasets/[name]', { name })}?${q}#history`;
  };
  const exploreHref = (node: string) => `${resolve('/explore')}?${exploreQuery(target, node)}`;

  // --- commits older than the record --------------------------------------------------------
  type Search = { busy: boolean; found?: Found[]; more?: boolean; error?: string };
  let found = $state<Record<string, Search>>({});

  async function find(g: api.RecordedGroup) {
    const shown = view;
    if (!shown?.results) return;
    const k = groupKey(g);
    const ds = shown.target;
    const { language } = shown.timeline;
    const owns = reads.claim(`find ${k}`);
    const signal = reads.signal(`find ${k}`);
    found[k] = { busy: true };
    try {
      const group = { shape: g.shape, component: g.component, path: g.path ?? null };
      const r = await api.findIntroduced(ds, { group, language }, signal);
      let answer: api.IntroducedResults;
      if (isTask(r)) {
        const t = await followTask(r.id, () => {}, { signal });
        if (t.state !== 'done') throw new Error(t.message ?? `The search was ${t.state}.`);
        answer = t.detail as api.IntroducedResults;
      } else answer = r;
      if (!owns() || view !== shown) return;
      if (answer.head !== shown.results.head)
        throw new Error('The dataset changed. Search again once the card shows its results.');
      found[k] = { busy: false, found: foundCommits(answer.results), more: answer.more };
    } catch (e) {
      if (owns() && view === shown && !isAbort(e))
        found[k] = { busy: false, error: api.errorMessage(e) };
    }
  }

  let backfilling = $state<{ target: string; task: api.Task } | null>(null);
  let starting = $state(false);
  let every = $state(1);
  async function backfill() {
    const ds = target;
    starting = true;
    try {
      const task = await api.backfillValidation(ds, { every, language });
      if (ds === target) backfilling = { target: ds, task };
    } catch (e) {
      toasts.error('Could not validate past commits', e);
    } finally {
      starting = false;
    }
  }
  function backfilled(t: api.Task) {
    if (t.state === 'done') {
      backfilling = null;
      toasts.push('success', 'Validated past commits', t.message);
      void load();
    }
  }
  const mode = $derived(view?.guards.find((g) => g.language === language)?.mode);
</script>

{#if view && timeline}
  <section class="panel" bind:this={panel} aria-label="Quality">
    <div class="panel-head">
      <h2>Quality</h2>
      <span class="spacer"></span>
      {#if view.guards.length > 1}
        <div class="segmented" role="group" aria-label="Quality language">
          {#each view.guards as g (g.language)}
            <button aria-pressed={language === g.language} onclick={() => (picked = g.language)}
              >{g.language === 'shex' ? 'ShEx' : 'SHACL'}</button
            >
          {/each}
        </div>
      {:else}
        <span class="badge">{language === 'shex' ? 'ShEx' : 'SHACL'}</span>
      {/if}
      {#if mode}<span class="badge" title="Mode">{mode}</span>{/if}
    </div>
    <div class="panel-body q">
      {#if points.length === 0}
        <p class="faint">The record starts with the next validated write.</p>
      {:else}
        <div class="tools">
          <label
            >Range
            <select class="select sm" bind:value={range}>
              {#each RANGES as n (n)}
                <option value={n}>Last {fmtInt(n)} commits</option>
              {/each}
            </select></label
          >
          {#if timed}
            <label
              >Axis
              <select class="select sm" bind:value={axis}
                ><option value="commit">Commits</option><option value="time">Time</option></select
              ></label
            >
          {/if}
          <span class="spacer"></span>
          <button class="btn sm" aria-pressed={asTable} onclick={() => (asTable = !asTable)}
            >Table</button
          >
        </div>
        {#if asTable}
          {@render table()}
        {:else}
          {@render chart()}
        {/if}
        {#if timeline.more}
          <p class="faint">Earlier recorded commits are outside this range.</p>
        {/if}
        {#if marked.length}
          <ul class="jumps" aria-label="Jumps">
            {#each marked.slice(0, 5) as p (p.commit)}
              {@const top = introducedGroups(timeline, p.entry)[0]}
              <li>
                <span class="mark" aria-hidden="true">▲</span>
                {#if p.entry.after == null}
                  <a href={historyHref(p.commit)}>commit {p.commit}</a>
                {:else}{introducedText(p.commit, p.entry.after)}{/if}
                {#if byline(p.entry)}<span class="faint">· {byline(p.entry)}</span>{/if}
                · +{fmtInt(p.entry.introducedCount ?? 0)}
                {#if top}<span class="mono">({groupText(top.group)})</span>{/if}
              </li>
            {/each}
            {#if marked.length > 5}
              <li class="faint">
                and {fmtInt(marked.length - 5)} earlier jumps, marked on the chart
              </li>
            {/if}
          </ul>
        {/if}
      {/if}
      {@render past()}
      {@render current()}
    </div>
  </section>
{:else if error}
  <section class="panel" aria-label="Quality">
    <div class="panel-head"><h2>Quality</h2></div>
    <div class="panel-body q">
      <p class="faint">Could not load the quality record: {error}</p>
      <div><button class="btn sm" onclick={() => void load()}>Retry</button></div>
    </div>
  </section>
{/if}

{#snippet chart()}
  <div class="chart">
    <div class="names" style:height="{tall}px">
      {#each series as s (s.severity)}
        <div class="name" style:top="{s.top - 4}px">
          <span class="key {s.severity}"></span>
          <span class="what">{severityName(s.severity, language)}</span>
          <span class="now"
            ><strong>{fmtInt(s.now)}</strong> now
            <span class="faint">· max {fmtInt(s.max)}</span></span
          >
        </div>
      {/each}
    </div>
    <!-- a slider announces the commit it is on, and the arrow keys move it -->
    <div
      class="plot"
      role="slider"
      tabindex="0"
      aria-label="Commit"
      aria-valuemin={0}
      aria-valuemax={points.length - 1}
      aria-valuenow={focus ?? points.length - 1}
      aria-valuetext={describePoint(active ?? last, language)}
      bind:clientWidth={width}
      onpointermove={point}
      onpointerdown={point}
      onpointerleave={() => (focus = null)}
      onkeydown={key}
      onfocus={() => (focus ??= points.length - 1)}
      onblur={() => (focus = null)}
    >
      <svg {width} height={tall} role="img" aria-label={summary(points, language)}>
        {#each spans as s, i (i)}
          <rect
            class="gap"
            x={s.from}
            y={TOP - 4}
            width={Math.max(2, s.to - s.from)}
            height={tall - TOP}
          ></rect>
        {/each}
        {#each series as s (s.severity)}
          <g transform="translate(0 {s.top})">
            <line class="base" x1="0" x2={width} y1={BAND} y2={BAND}></line>
            <path class="line {s.severity}" d={s.d}></path>
          </g>
        {/each}
        {#each marked as p (p.commit)}
          <text class="jump" x={Math.min(Math.max(x(p), 5), width - 5)} y="10">▲</text>
        {/each}
        {#if cursorAt != null}
          <line class="cursor" x1={cursorAt} x2={cursorAt} y1={TOP - 4} y2={tall}></line>
        {/if}
        {#if active}
          <line class="cross" x1={x(active)} x2={x(active)} y1={TOP - 4} y2={tall}></line>
          {#each series as s (s.severity)}
            {#if active.counts}
              <circle
                class="dot {s.severity}"
                cx={x(active)}
                cy={s.top + (s.max ? BAND - (active.counts[s.severity] / s.max) * BAND : BAND)}
                r="4"
              ></circle>
            {/if}
          {/each}
        {/if}
      </svg>
      {#if active}
        <div
          class="tip"
          aria-hidden="true"
          style:left="{Math.min(Math.max(x(active), 0), width)}px"
          style:transform="translateX({width ? -(x(active) / width) * 100 : 0}%)"
        >
          {describePoint(active, language)}
          {#if active.entry.time}<span class="faint">{fmtCommitTime(active.entry.time)}</span>{/if}
        </div>
      {/if}
    </div>
    <div class="ends faint">
      {#if by === 'time'}
        <span>{fmtCommitTime(points[0].entry.time ?? '')}</span>
        <span>{fmtCommitTime(last.entry.time ?? '')}</span>
      {:else}
        <span>commit {points[0].commit}</span>
        {#if end && end.commit !== points[0].commit}<span>{end.commit}</span>{/if}
      {/if}
    </div>
  </div>
  {#if spans.length}
    <p class="faint legend"><span class="key gap"></span> commits without recorded results</p>
  {/if}
{/snippet}

{#snippet table()}
  <div class="scroll">
    <table class="data">
      <caption class="sr-only">Recorded commits</caption>
      <thead>
        <tr><th>Commit</th><th>Write</th><th>Results after</th><th>Change</th></tr>
      </thead>
      <tbody>
        <!-- a new configuration adds an entry for a commit that has one -->
        {#each [...points].reverse() as p, i (i)}
          <tr>
            <td class="num"
              >{p.commit}{#if p.jump}<span title="Jump"> ▲</span>{/if}</td
            >
            <td>{byline(p.entry) || '—'}</td>
            {#if p.counts}
              <td>{countsOf(p.counts, language)}</td>
              <td
                >{changeText(p.entry)}{#if p.entry.reconfigured}
                  <span class="faint">(new validation configuration)</span
                  >{/if}{#if p.entry.backfilled}
                  <span class="faint">(backfilled)</span>{/if}</td
              >
            {:else}
              <td class="faint" colspan="2"
                >{p.entry.gap === 'bypassed' ? 'Not validated' : 'Results not recorded'}</td
              >
            {/if}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/snippet}

{#snippet past()}
  {@const recorded = timeline?.recordedFrom ?? 0}
  {@const first = timeline?.firstCommit ?? recorded}
  {#if backfilling?.target === target}
    <TaskProgress task={backfilling.task} onfinish={backfilled} />
    {#if !isActive(backfilling.task)}
      <p class="faint">The validation of past commits ended: {backfilling.task.message ?? ''}</p>
    {/if}
  {:else if recorded}
    <div class="older">
      <span class="faint">{pastText(first, recorded)}</span>
      {#if canEdit && at == null}
        <select class="select sm" bind:value={every} aria-label="Commits to validate">
          <option value={1}>Every commit</option>
          <option value={10}>One commit in 10</option>
          <option value={100}>One commit in 100</option>
        </select>
        <button
          class="btn sm"
          disabled={starting}
          title="Validate the readable commits before the record with the current configuration"
          onclick={backfill}>Backfill</button
        >
      {/if}
    </div>
  {/if}
{/snippet}

{#snippet current()}
  {@const r = view?.results}
  {#if !r}
    <p class="faint">
      {at == null
        ? 'The head was not validated. The next validated write records its results.'
        : `The record does not have the results of commit ${at}.`}
    </p>
  {:else if noResults(r)}
    <p class="faint">{at == null ? 'No results at the head.' : `No results at commit ${at}.`}</p>
  {:else}
    {#if r.truncated}
      <p>
        {at == null ? 'The head has' : `Commit ${at} has`}
        {countsOf(r.bySeverity, language)}.
        <span class="faint"
          >These are too many to follow one by one, so their introducing commits are not known.</span
        >
      </p>
    {/if}
    {#if r.groups.length}{@render grouped(r)}{/if}
  {/if}
{/snippet}

{#snippet grouped(r: api.ValidationResults)}
  <div class="scroll">
    <table class="data groups">
      <caption>{at == null ? 'Current results by shape' : `Results at commit ${at}`}</caption>
      <thead>
        <tr
          ><th>Shape</th><th>Constraint</th><th>Path</th><th class="num">Results</th><th
            >Introduced in</th
          ></tr
        >
      </thead>
      <tbody>
        {#each r.groups as g (groupKey(g))}
          {@const k = groupKey(g)}
          {@const isOpen = opened?.key === k}
          <tr>
            <td class="mono">
              {#if r.truncated}{iri(g.shape)}{:else}<button
                  class="open"
                  aria-expanded={isOpen}
                  title="List the results"
                  onclick={() => toggle(g)}
                  ><Icon name={isOpen ? 'chevronDown' : 'chevron'} size={11} />
                  {iri(g.shape)}</button
                >{/if}
            </td>
            <td title={g.component}>{groupConstraint(g, language)}</td>
            <td class="mono" title={g.path ?? undefined}>{g.path ? iri(g.path) : '—'}</td>
            <td class="num">{fmtInt(g.count)}</td>
            <td>{@render introduced(g, k)}</td>
          </tr>
          {#if isOpen}
            <tr><td colspan="5" class="inner">{@render listed()}</td></tr>
          {/if}
        {/each}
      </tbody>
    </table>
  </div>
{/snippet}

{#snippet introduced(g: api.RecordedGroup, k: string)}
  {@const s = found[k]}
  {@const others = g.introducedIn.slice(COMMITS)}
  {@const rest = others.reduce((n, c) => n + c.count, 0) + (g.introducedInOthers ?? 0)}
  <ul class="commits">
    {#each g.introducedIn.slice(0, COMMITS) as c (`${c.commit} ${c.after}`)}
      <li>
        <strong>{fmtInt(c.count)}</strong>
        {introducedText(c.commit, c.after)}
        <!-- one of several commits introduced the others, so no diff shows how -->
        {#if c.after == null}
          {#if byline(c)}<span class="faint">({byline(c)})</span>{/if}
          <a
            href={historyHref(c.commit)}
            aria-label="Changes of commit {c.commit}"
            title="Show what commit {c.commit} changed">diff</a
          >
        {/if}
      </li>
    {/each}
    {#if rest}<li class="faint">{fmtInt(rest)} in earlier commits</li>{/if}
    {#if g.older}
      {#if s?.found}
        {#each s.found as f (f.text)}
          <li>
            <strong>{fmtInt(f.count)}</strong>
            {f.text}
            {#if f.commit != null}
              <a href={historyHref(f.commit)} aria-label="Changes of commit {f.commit}">diff</a>
            {/if}
          </li>
        {/each}
        {#if s.more}<li class="faint">The search covers the first 100 results.</li>{/if}
      {:else}
        <li>
          <strong>{fmtInt(g.older)}</strong> older than the record
          {#if at == null}
            <button
              class="btn ghost sm"
              disabled={s?.busy}
              aria-label="Find the commits that introduced {groupText(g)}"
              onclick={() => find(g)}>{s?.busy ? 'Searching…' : 'Find'}</button
            >
          {/if}
          {#if s?.error}<span class="failed" role="alert">{s.error}</span>{/if}
        </li>
      {/if}
    {/if}
  </ul>
{/snippet}

{#snippet listed()}
  {#if opened?.error}
    <p class="failed" role="alert">{opened.error}</p>
  {:else if !opened?.open}
    <p class="faint"><span class="spinner"></span> Loading…</p>
  {:else}
    <ul class="results" aria-label="Results">
      {#each opened.open.rows as { r, since, after, alike }, i (i)}
        <li>
          {#if r.focus.type === 'uri'}
            <a
              class="mono"
              href={exploreHref(r.focus.value)}
              title="Open in Explore"
              onclick={() => app.setDataset(name)}>{iri(r.focus.value)}</a
            >
          {:else}<TermView term={r.focus} {prefixes} />{/if}
          {#if r.value}<TermView term={r.value} {prefixes} />{/if}
          {#if r.messages[0]}<span>{r.messages[0]}</span>{/if}
          {#if alike}<span class="faint">and {fmtInt(alike)} alike</span>{/if}
          <span class="faint"
            >{since == null ? 'older than the record' : introducedText(since, after)}</span
          >
        </li>
      {/each}
    </ul>
    {#if opened.open.total > LISTED}
      <p class="faint">The first {LISTED} of {fmtInt(opened.open.total)} results.</p>
    {/if}
  {/if}
{/snippet}

<style>
  .q {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 10px;
    font-size: var(--fs-sm);
  }
  .q p {
    margin: 0;
  }
  .tools,
  .older {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 12px;
  }
  .tools label {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--text-2);
  }
  .chart {
    display: grid;
    grid-template-columns: 9rem minmax(0, 1fr);
    column-gap: 12px;
  }
  .names {
    position: relative;
  }
  .name {
    position: absolute;
    display: grid;
    grid-template-columns: 10px minmax(0, 1fr);
    column-gap: 6px;
    align-items: center;
  }
  .now {
    grid-column: 2;
    white-space: nowrap;
  }
  .key {
    width: 10px;
    height: 2px;
    background: currentcolor;
  }
  .key.gap {
    display: inline-block;
    height: 10px;
    background: var(--surface-3);
  }
  .violation {
    color: var(--danger);
  }
  .warning {
    color: var(--warn);
  }
  .info {
    color: var(--iri);
  }
  .plot {
    position: relative;
    min-width: 0;
    touch-action: pan-y;
  }
  .plot:focus-visible {
    outline: 2px solid var(--iri);
    outline-offset: 3px;
    border-radius: var(--r-sm);
  }
  svg {
    display: block;
    overflow: visible;
  }
  .base {
    stroke: var(--border);
  }
  .line {
    fill: none;
    stroke: currentcolor;
    stroke-width: 2;
    stroke-linejoin: round;
    stroke-linecap: round;
  }
  .dot {
    fill: currentcolor;
    stroke: var(--surface);
    stroke-width: 2;
  }
  rect.gap {
    fill: var(--surface-3);
  }
  .cross {
    stroke: var(--border-strong);
  }
  .cursor {
    stroke: var(--spark-ink);
    stroke-width: 2;
    stroke-dasharray: 3 3;
  }
  .jump {
    fill: var(--text-2);
    font-size: 9px;
    text-anchor: middle;
  }
  .tip {
    position: absolute;
    top: 100%;
    z-index: 5;
    width: max-content;
    max-width: min(20rem, 100%);
    padding: 6px 8px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface);
    box-shadow: 0 4px 14px rgb(0 0 0 / 14%);
    overflow-wrap: anywhere;
    pointer-events: none;
  }
  .tip .faint {
    display: block;
  }
  .ends {
    grid-column: 2;
    display: flex;
    justify-content: space-between;
    gap: 8px;
  }
  .legend {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .jumps,
  .commits,
  .results {
    display: grid;
    gap: 4px;
    margin: 0;
    padding: 0;
    list-style: none;
    overflow-wrap: anywhere;
  }
  .mark {
    color: var(--text-2);
    font-size: 9px;
  }
  .scroll {
    overflow: auto;
    max-height: 26rem;
  }
  caption {
    padding-bottom: 4px;
    color: var(--text-2);
    text-align: left;
  }
  .num {
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .groups td {
    vertical-align: top;
  }
  .open {
    display: inline-flex;
    align-items: baseline;
    gap: 4px;
    padding: 0;
    border: 0;
    background: none;
    color: var(--iri);
    font: inherit;
    text-align: left;
    cursor: pointer;
    overflow-wrap: anywhere;
  }
  .inner {
    padding-left: 1.6rem;
  }
  .results li {
    display: flex;
    flex-wrap: wrap;
    gap: 2px 10px;
  }
  .failed {
    color: var(--danger);
  }
  @media (max-width: 760px) {
    .chart {
      grid-template-columns: 7rem minmax(0, 1fr);
    }
  }
</style>
