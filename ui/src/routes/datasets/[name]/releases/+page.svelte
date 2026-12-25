<script lang="ts">
  // The release board: what merging `source` into `target` does to the stored answers of the
  // dataset, grouped by the gate suite that pins each one, and the vocabulary lock changes the
  // source proposes. It only reads. The merge page is where a release is merged.
  import { goto } from '$app/navigation';
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import { onDestroy, tick, untrack } from 'svelte';
  import DependencyUpgrade from '$components/DependencyUpgrade.svelte';
  import Icon from '$components/Icon.svelte';
  import PageActions from '$components/PageActions.svelte';
  import ReleaseEvidence from '$components/ReleaseEvidence.svelte';
  import ReleaseGrid from '$components/ReleaseGrid.svelte';
  import SubTabs from '$components/SubTabs.svelte';
  import { MAIN } from '$lib/branches';
  import { fmtInt } from '$lib/format';
  import { mergeHref } from '$lib/merge-page';
  import { poll } from '$lib/poll';
  import { countCells, SETTLED, STATUS_LABEL } from '$lib/release-board';
  import { COMPARE_BATCH, ReleaseBoardState } from '$lib/release-board.svelte';

  type Tab = 'answers' | 'dependencies';

  const name = $derived(page.params.name ?? '');
  const source = $derived(page.url.searchParams.get('source')?.trim() ?? '');
  const target = $derived(page.url.searchParams.get('target')?.trim() || MAIN);
  const tab = $derived<Tab>(
    page.url.searchParams.get('tab') === 'dependencies' ? 'dependencies' : 'answers',
  );
  const datasetPath = $derived(resolve('/datasets/[name]', { name }));

  const board = new ReleaseBoardState();
  onDestroy(() => board.destroy());
  $effect(() => {
    const [ds, s, t] = [name, source, target];
    untrack(() => void board.setContext(ds, s, t));
  });
  $effect(() => {
    const p = poll(() => board.checkFresh(), {
      interval: 15_000,
      maxIdle: 60_000,
      immediate: false,
      when: () => board.phase === 'ready' && !board.stale.length,
    });
    return () => p.stop();
  });

  const branchNames = $derived(board.branchList?.map((b) => b.name) ?? []);
  const counts = $derived(countCells(board.groups));
  const verdict = $derived(board.preview?.gate);

  function setParam(key: string, value: string | null) {
    const q = new URLSearchParams(page.url.searchParams);
    if (value) q.set(key, value);
    else q.delete(key);
    return goto(`${resolve('/datasets/[name]/releases', { name })}?${q}`, {
      replaceState: true,
      keepFocus: true,
      noScroll: true,
    });
  }

  // --- focus: into the evidence when it opens, and back to the state it came from ----------

  let grid = $state<ReleaseGrid>();
  let evidence = $state<ReleaseEvidence>();
  let title = $state<HTMLHeadingElement>();

  async function open(key: string) {
    // from the upgrade view it only opens; on the board a second press closes
    if (tab !== 'answers') await setParam('tab', null);
    else if (board.selectedKey === key) return close();
    board.open(key);
    await tick();
    evidence?.focus();
  }

  function close() {
    const key = board.selectedKey;
    board.close();
    if (key) restore(key);
  }

  async function restore(key: string) {
    await tick();
    if (!grid?.focusCell(key)) title?.focus();
  }

  // a refresh that no longer lists the open answer takes the focused panel away
  let last: string | null = null;
  $effect(() => {
    const key = board.selectedKey;
    const before = last;
    last = key;
    if (before && !key && board.phase === 'ready' && document.activeElement === document.body)
      void untrack(() => restore(before));
  });

  const PHASE = {
    unauthorized: 'You may not read this release.',
    unsupported: 'This server cannot preview a merge.',
    unavailable: 'The release could not be read.',
  };
</script>

<svelte:head><title>Release board of {name} | Sparkles</title></svelte:head>

<div class="page page-container">
  <header class="page-head">
    <nav class="breadcrumbs" aria-label="Breadcrumbs">
      <a href={resolve('/datasets')}>Datasets</a><Icon name="chevron" size={12} /><a
        href={datasetPath}>{name}</a
      ><Icon name="chevron" size={12} /><span aria-current="page">Release board</span>
    </nav>
    <h1 tabindex="-1" bind:this={title}>Release board</h1>
    <PageActions>
      {#if source && source !== target}
        <a class="btn" href={mergeHref(datasetPath, source, target)}
          ><Icon name="merge" size={14} /> Merge page</a
        >
      {/if}
      <button
        class="btn"
        data-primary
        onclick={() => board.load()}
        disabled={board.phase === 'loading' || board.refreshing}
      >
        {#if board.refreshing}<span class="spinner"></span>{:else}<Icon
            name="refresh"
            size={14}
          />{/if} Refresh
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
        onchange={(e) => setParam('source', e.currentTarget.value)}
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
        onchange={(e) => setParam('target', e.currentTarget.value)}
      >
        {#if !branchNames.includes(target)}<option value={target}>{target}</option>{/if}
        {#each branchNames as b (b)}<option value={b} disabled={b === source}>{b}</option>{/each}
      </select>
    </label>
  </div>

  {#if board.phase === 'loading'}
    <p class="faint row" role="status" data-phase="loading">
      <span class="spinner"></span> Running the gates and reading the answers…
    </p>
  {:else if board.phase === 'unauthorized' || board.phase === 'unsupported' || board.phase === 'unavailable'}
    <div class="error-box" role="alert" data-phase={board.phase}>
      <strong>{PHASE[board.phase]}</strong>
      <span class="muted">{board.message}</span>
    </div>
  {:else if !source}
    <p class="faint">Choose the branch to release.</p>
  {:else if source === target}
    <p class="faint">Choose two different branches.</p>
  {:else if board.phase === 'ready' && board.preview}
    {@const p = board.preview}
    {#if board.stale.length}
      <div class="stale" role="status" data-phase="stale">
        <Icon name="alert" size={14} />
        <span
          >This board is out of date. {board.stale.join(' ')} It still describes
          <span class="mono">{p.source.branch}@{p.source.seq}</span>
          and <span class="mono">{p.target.branch}@{p.target.seq}</span>.</span
        >
        <button class="btn sm" onclick={() => board.load()} disabled={board.refreshing}
          >Refresh now</button
        >
      </div>
    {:else if board.unchecked}
      <p class="muted small" role="status">
        Could not check for newer commits: {board.unchecked}
      </p>
    {/if}
    {#each board.problems as x (x.part + x.message)}
      <div class="error-box" role="alert" data-state={x.state}>
        <strong
          >{x.part}
          {x.state === 'unauthorized'
            ? 'are not visible to you.'
            : x.state === 'unsupported'
              ? 'are not supported by this server.'
              : 'could not be read in full.'}</strong
        >
        <span class="muted">{x.message}</span>
      </div>
    {/each}

    <section class="panel" aria-labelledby="release-summary">
      <div class="panel-head">
        <h2 id="release-summary">
          <span class="mono">{p.source.branch}@{p.source.seq}</span> into
          <span class="mono">{p.target.branch}@{p.target.seq}</span>
        </h2>
        {#if verdict}
          <span class="badge {verdict.passed ? 'ok' : 'danger'}"
            >{verdict.passed ? 'Every gate passes' : 'The gates refuse the merge'}</span
          >
        {:else if board.gatesKnown}
          <span class="badge">No gate verdict</span>
        {/if}
      </div>
      <ul class="counts" aria-label="Answers by state">
        {#each SETTLED as s (s)}
          <li data-count={s}>
            <strong>{fmtInt(counts[s])}</strong>
            {STATUS_LABEL[s].toLowerCase()}
          </li>
        {/each}
        {#if counts.open}
          <li data-count="open"><strong>{fmtInt(counts.open)}</strong> not compared yet</li>
        {/if}
      </ul>
      <p class="faint note">
        Answers are compared row by row over asserted data, without regard to row order.
      </p>
      {#if board.headsOnly}
        <p class="note" role="note" data-heads-only>
          These states compare the branch heads, not the merge candidate. {board.headsOnly}
        </p>
      {/if}
    </section>

    <SubTabs
      label="Release views"
      items={[
        { id: 'answers', label: 'Answers' },
        {
          id: 'dependencies',
          label: 'Vocabulary upgrades',
          count:
            board.proposals?.state === 'ready' && !board.proposals.value.truncated
              ? board.proposals.value.proposals.length
              : undefined,
        },
      ]}
      value={tab}
      onchange={(id: Tab) => setParam('tab', id === 'answers' ? null : id)}
    />

    {#if tab === 'answers'}
      <div
        id="panel-answers"
        class="answers"
        class:open={!!board.selected}
        role="tabpanel"
        aria-labelledby="tab-answers"
      >
        <div class="stack">
          {#if board.groups.length}
            <ReleaseGrid
              bind:this={grid}
              groups={board.groups}
              selected={board.selectedKey}
              onopen={open}
              gatesKnown={board.gatesKnown}
            />
            {#if board.waiting}
              <p class="row">
                <span class="faint">{fmtInt(board.waiting)} answers are not compared.</span>
                <button
                  class="btn sm"
                  disabled={board.comparing}
                  onclick={() => board.compareMore()}
                  >Compare {fmtInt(Math.min(board.waiting, COMPARE_BATCH))} more</button
                >
              </p>
            {/if}
          {:else if !board.problems.length}
            <p class="empty">
              {name} has no stored queries, and {p.target.branch} requires no gate suites.
            </p>
          {/if}
        </div>
        {#if board.selected}
          {#key board.selected.key}
            <ReleaseEvidence bind:this={evidence} {board} cell={board.selected} onclose={close} />
          {/key}
        {/if}
      </div>
    {:else}
      <div id="panel-dependencies" class="stack" role="tabpanel" aria-labelledby="tab-dependencies">
        <DependencyUpgrade
          proposals={board.proposals}
          groups={board.groups}
          source={p.source.branch}
          target={p.target.branch}
          gatesKnown={board.gatesKnown}
          onopen={open}
        />
      </div>
    {/if}
  {/if}
</div>

<style>
  .page-context .select {
    max-width: 200px;
  }
  .stale {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    padding: var(--sp-2-5) var(--sp-3);
    border-radius: var(--r);
    background: var(--warn-soft);
    font-size: var(--fs-sm);
  }
  .counts {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 24px;
    margin: 0;
    padding: 10px 14px 0;
    list-style: none;
    font-size: var(--fs-sm);
  }
  .note {
    margin: 0;
    padding: 6px 14px 10px;
    font-size: var(--fs-xs);
  }
  .stack {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    align-content: start;
    gap: var(--gap);
    min-width: 0;
  }
  .answers {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--gap);
    align-items: start;
  }
  @media (min-width: 1300px) {
    .answers.open {
      grid-template-columns: minmax(0, 3fr) minmax(0, 2fr);
    }
  }
</style>
