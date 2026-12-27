<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import * as b from '$lib/backups';
  import { fmtCommitAge, fmtDedup } from '$lib/backups-format';
  import { fmtBytes, fmtRelative, fmtTime } from '$lib/format';
  import { LatestRun } from '$lib/supersede';
  import BackupDialogs from './BackupDialogs.svelte';
  import FilterGroup from './FilterGroup.svelte';
  import Icon from './Icon.svelte';

  let {
    repositories,
    admin,
    fallback = false,
    readOnly = false,
    dataset = $bindable(''),
    refreshKey = 0,
  }: {
    repositories: (b.Repository | b.RepositoryBrief)[];
    /** Server admin: every repository's listing; others see their datasets' backups. */
    admin: boolean;
    fallback?: boolean;
    readOnly?: boolean;
    /** The dataset filter (kept in the URL by the page). */
    dataset?: string;
    refreshKey?: number;
  } = $props();

  const PAGE = 100;

  let backups = $state<b.BackupSummary[]>([]);
  let problems = $state<string[]>([]);
  let loading = $state(false);
  let loaded = $state(false);
  let repo = $state('');
  let policy = $state('');
  let search = $state('');
  let shown = $state(PAGE);
  let now = $state(Date.now());
  let dialogs: BackupDialogs | undefined = $state();
  const runs = new LatestRun();
  let destroyed = false;
  onDestroy(() => {
    destroyed = true;
    runs.abortAll();
  });

  async function load() {
    if (destroyed) return;
    const latest = runs.claim('backups');
    // the rows go with the caller who read them, and nobody reads them for the next one yet
    if (auth.caller === null) {
      backups = [];
      problems = [];
      loading = loaded = false;
      return;
    }
    const { tenure } = auth;
    const repositoryView = admin && !fallback;
    const owns = () => latest() && !tenure.aborted && repositoryView === (admin && !fallback);
    const view = {
      signal: AbortSignal.any([tenure, runs.signal('backups')!]),
      active: owns,
    };
    loading = true;
    const errors: string[] = [];
    const all = new Map<string, b.BackupSummary>();
    const sources: { name: string; read: () => Promise<b.BackupSummary[]> }[] = [];
    if (repositoryView) {
      for (const r of repositories.filter(b.isFull)) {
        if (!r.status.reachable)
          errors.push(`${r.name} is unreachable${r.status.error ? ': ' + r.status.error : ''}`);
        else sources.push({ name: r.name, read: () => b.allRepositoryBackups(r.name, view) });
      }
    } else {
      for (const name of mine)
        sources.push({
          name,
          read: async () => (await b.datasetBackups(name, view.signal)).backups,
        });
    }
    backups = [];
    problems = [...errors];
    await Promise.all(
      sources.map(async ({ name, read }) => {
        try {
          const rows = await read();
          if (!owns()) return;
          for (const x of rows) all.set(JSON.stringify([x.repository, x.name]), x);
          backups = [...all.values()].sort((x, y) => y.completed.localeCompare(x.completed));
        } catch (e) {
          if (owns()) problems = [...problems, `${name}: ${api.errorMessage(e)}`];
        }
      }),
    );
    if (!owns()) return;
    loading = false;
    loaded = true;
    now = Date.now();
  }

  const mine = $derived(
    app.datasets.filter((d) => auth.holder(d.name, 'admin') !== null).map((d) => d.name),
  );
  const inventory = $derived(
    JSON.stringify([
      auth.caller,
      admin && !fallback ? repositories.map((r) => [r.name, b.reachable(r)]) : mine,
    ]),
  );
  $effect(() => {
    void refreshKey;
    void inventory;
    void admin;
    void fallback;
    untrack(() => void load());
    return () => runs.abortAll();
  });

  onMount(() => {
    const t = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(t);
  });

  const repoNames = $derived([...new Set(backups.map((x) => x.repository))].sort());
  const dsNames = $derived([...new Set(backups.map((x) => x.dataset.name))].sort());
  const policies = $derived(
    [...new Set(backups.flatMap((x) => (x.policy ? [x.policy] : [])))].sort(),
  );
  const readonlyRepos = $derived(repositories.filter(b.isReadonly).map((r) => r.name));

  const filtered = $derived.by(() => {
    const q = search.trim().toLowerCase();
    return backups.filter(
      (x) =>
        (!repo || x.repository === repo) &&
        (!dataset || x.dataset.name === dataset) &&
        (!policy || (policy === '-' ? !x.policy : x.policy === policy)) &&
        (!q ||
          x.name.toLowerCase().includes(q) ||
          (x.note ?? '').toLowerCase().includes(q) ||
          x.dataset.name.toLowerCase().includes(q)),
    );
  });

  /** How the backup's dataset relates to the live one of that name. */
  function lineage(x: b.BackupSummary): { label: string; title: string } | null {
    const live = app.datasets.find((d) => d.name === x.dataset.name);
    if (!live)
      return { label: 'not on this server', title: 'This server has no dataset with this name' };
    if (live.id && live.id !== x.dataset.id)
      return {
        label: 'other lineage',
        title: `Dataset id ${x.dataset.id}; the live ${live.name} is ${live.id}`,
      };
    return null;
  }

  const canAdmin = (x: b.BackupSummary) => auth.holder(x.dataset.name, 'admin') !== null;
</script>

<div class="bar">
  <label class="search">
    <Icon name="search" size={13} />
    <input
      class="input"
      type="search"
      bind:value={search}
      placeholder="Search names and notes"
      aria-label="Search backups"
    />
  </label>
  <FilterGroup active={[repo, dataset, policy].filter(Boolean).length}>
    <select class="select" bind:value={repo} aria-label="Repository">
      <option value="">All repositories</option>
      {#each repoNames as r (r)}<option value={r}>{r}</option>{/each}
    </select>
    <select class="select" bind:value={dataset} aria-label="Dataset">
      <option value="">All datasets</option>
      {#each dsNames as d (d)}<option value={d}>{d}</option>{/each}
      {#if dataset && !dsNames.includes(dataset)}<option value={dataset}>{dataset}</option>{/if}
    </select>
    <select class="select" bind:value={policy} aria-label="Policy">
      <option value="">Any origin</option>
      <option value="-">Made by hand</option>
      {#each policies as p (p)}<option value={p}>Policy {p}</option>{/each}
    </select>
  </FilterGroup>
  <span class="bar-end">
    <span class="faint small">{filtered.length} of {backups.length}</span>
    <button class="btn ghost icon sm" onclick={load} disabled={loading} aria-label="Reload backups">
      {#if loading}<span class="spinner"></span>{:else}<Icon name="refresh" size={13} />{/if}
    </button>
  </span>
</div>

{#each problems as p (p)}
  <p class="problem"><Icon name="alert" size={13} /> {p}</p>
{/each}

<section class="panel">
  <div class="scroll-x">
    <table class="data">
      <thead>
        <tr>
          <th>Name</th>
          <th>Dataset</th>
          <th>Commit</th>
          <th>Completed</th>
          <th class="num" title="Sum of the file sizes">Size</th>
          <th class="num" title="New bytes this backup added to the repository">Added</th>
          <th class="num" title="Total size divided by added bytes">Dedup</th>
          <th>Policy</th>
          <th>Verified</th>
          <th></th>
        </tr>
      </thead>
      <tbody>
        {#each filtered.slice(0, shown) as x (`${x.repository}/${x.name}`)}
          {@const lin = lineage(x)}
          <tr>
            <td class="name">
              <button
                class="linkish mono"
                onclick={() => dialogs?.show('details', x)}
                title="Details of {x.name}">{x.name}</button
              >
              <div class="faint small">
                {x.repository}{#if x.note}<span> · {x.note}</span>{/if}
              </div>
            </td>
            <td>
              <span class="mono">{x.dataset.name}</span>
              {#if b.fromMemory(x)}<span class="badge" title="A backup of an in-memory dataset"
                  >in-memory</span
                >{/if}
              {#if lin}<span class="badge warn" title={lin.title}>{lin.label}</span>{/if}
            </td>
            <td class="small" title={fmtTime(x.commit.timestamp)}>{fmtCommitAge(x.commit, now)}</td>
            <td class="small" title={fmtTime(x.completed)}>{fmtRelative(x.completed, now)}</td>
            <td class="num small">{fmtBytes(x.logicalBytes)}</td>
            <td class="num small">{fmtBytes(x.addedBytes)}</td>
            <td class="num small">{fmtDedup(x)}</td>
            <td class="small">
              {#if x.policy}<span class="mono">{x.policy}</span>{:else}<span class="faint"
                  >hand</span
                >{/if}
            </td>
            <td>
              {#if x.verified}
                <span
                  class="badge {x.verified.status === 'ok'
                    ? 'ok'
                    : x.verified.status === 'error'
                      ? 'danger'
                      : 'warn'}"
                  title="{x.verified.level}, {fmtTime(x.verified.at)}">{x.verified.status}</span
                >
              {:else}<span class="faint">—</span>{/if}
            </td>
            <td class="actions">
              <div class="cell-actions">
                {#if canAdmin(x)}
                  <button class="btn sm" onclick={() => dialogs?.show('restore', x)}>Restore</button
                  >
                  <button class="btn sm" onclick={() => dialogs?.show('verify', x)}>Verify</button>
                  {#if !readonlyRepos.includes(x.repository)}
                    <button
                      class="btn sm icon danger"
                      onclick={() => dialogs?.show('delete', x)}
                      aria-label="Delete {x.name}"
                      title="Delete {x.name}"><Icon name="trash" size={12} /></button
                    >
                  {/if}
                {/if}
              </div>
            </td>
          </tr>
        {:else}
          <tr>
            <td colspan="10" class="faint">
              {#if !loaded}Loading…{:else if backups.length}No backups match the filters.{:else}No
                backups yet.{/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
  {#if filtered.length > shown}
    <button class="btn ghost sm more" onclick={() => (shown += PAGE)}
      >Show more ({filtered.length - shown} hidden)</button
    >
  {/if}
</section>

<BackupDialogs bind:this={dialogs} {backups} {readonlyRepos} {readOnly} onchanged={load} />

<style>
  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .search {
    display: flex;
    align-items: center;
    gap: 6px;
    padding-left: 8px;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface);
    color: var(--text-3);
  }
  .search input {
    border: 0;
    width: 220px;
    box-shadow: none;
  }
  .search:focus-within {
    border-color: var(--iri);
    box-shadow: var(--focus);
  }
  .bar-end {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--sp-2);
    margin-left: auto;
  }
  /* a phone: the search takes the row beside the Filter button */
  @media (max-width: 760px) {
    .search {
      flex: 1 1 10rem;
      min-width: 0;
    }
    .search input {
      flex: 1;
      width: auto;
      min-width: 0;
    }
  }
  .small {
    font-size: var(--fs-sm);
  }
  .problem {
    display: flex;
    align-items: center;
    gap: 6px;
    margin: 0;
    font-size: var(--fs-sm);
    color: var(--warn);
  }
  .scroll-x {
    overflow-x: auto;
  }
  .name {
    min-width: 12rem;
    max-width: 280px;
  }
  /* a backup's name stays on one line; a narrow table scrolls inside its box instead */
  .name .linkish {
    white-space: nowrap;
    text-align: left;
  }
  .linkish {
    border: 0;
    background: none;
    padding: 0;
    color: var(--text);
    font-weight: 600;
    cursor: pointer;
    font-family: var(--font-mono);
    font-size: var(--fs);
  }
  .linkish:hover {
    color: var(--iri);
    text-decoration: underline;
  }
  .actions {
    text-align: right;
    white-space: nowrap;
  }
  .more {
    margin: 6px 10px 10px;
  }
</style>
