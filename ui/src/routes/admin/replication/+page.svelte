<script lang="ts">
  // One dataset's replication: its role, its lag or its replicas, and the role changes
  // (`/$/replication/{ds}`). The top bar's dataset switcher chooses the dataset.
  import { onMount, untrack } from 'svelte';
  import { page } from '$app/state';
  import { app, toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { capped } from '$lib/dataset-storage';
  import { fmtDuration, fmtInt, fmtRelative, fmtTime } from '$lib/format';
  import { useCommands } from '$lib/launcher.svelte';
  import { poll } from '$lib/poll';
  import { DatasetRead } from '$lib/read-state.svelte';
  import {
    lagText,
    replicationHealth,
    replicationStatus,
    statusReport,
    topology,
    TOPOLOGY_TEXT,
  } from '$lib/replication';
  import Icon from '$components/Icon.svelte';
  import PageActions from '$components/PageActions.svelte';
  import ReadNotice from '$components/ReadNotice.svelte';
  import ReplicationControls from '$components/ReplicationControls.svelte';

  const POLL_MS = 5_000;
  const STALE_MS = 20_000;

  // a replica that is still downloading its first copy is in no dataset list, but its
  // address works
  const urlDs = $derived(page.url.searchParams.get('ds'));
  const ds = $derived(urlDs ?? app.current);
  $effect(() => {
    if (urlDs && urlDs !== app.current && app.datasets.some((d) => d.name === urlDs))
      app.setDataset(urlDs);
  });

  const read = new DatasetRead(replicationStatus, STALE_MS);
  let now = $state(Date.now());
  // a dataset just chosen shows nothing of the one before
  const status = $derived(read.ds === ds ? read.data : null);
  const phase = $derived(read.ds === ds ? read.phase(now) : 'loading');
  const place = $derived(status ? topology(status) : null);
  const health = $derived(status ? replicationHealth(status) : null);
  const admin = $derived(auth.loaded && auth.hasServer('server-admin'));

  onMount(() => {
    const tick = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(tick);
  });

  $effect(() => {
    const name = ds;
    if (!name) return;
    // the first read starts at once, and its state is no reason to start over
    const poller = untrack(() => poll((retry) => read.load(name, retry), { interval: POLL_MS }));
    return () => {
      poller.stop();
      read.stop();
    };
  });

  const refresh = () => {
    if (ds) void read.load(ds);
  };

  function changed(name: string) {
    // the dataset may have been switched while the server worked
    if (name !== ds) return;
    read.invalidate();
    refresh();
  }

  async function copy() {
    if (!status) return;
    try {
      await navigator.clipboard.writeText(statusReport(status, read.at, phase !== 'ready'));
      toasts.push('success', 'Copied the replication status');
    } catch (e) {
      toasts.error('Could not copy the replication status', e);
    }
  }

  /** An age the server gave when it answered, carried on to now. */
  const contactAge = $derived(
    status?.lastContactAgeMs == null ? null : status.lastContactAgeMs + Math.max(0, now - read.at),
  );

  let allFollowers = $state(false);
  const followers = $derived(
    capped(
      [...(status?.followers ?? [])].sort(
        (a, b) => b.lagCommits - a.lagCommits || a.name.localeCompare(b.name),
      ),
      allFollowers,
    ),
  );

  useCommands(() => [
    { id: 'replication.refresh', label: 'Refresh replication status', run: refresh },
    {
      id: 'replication.copy',
      label: 'Copy replication status',
      active: () => !!status,
      run: () => void copy(),
    },
  ]);
</script>

<svelte:head><title>Replication | Sparkles</title></svelte:head>

<div class="page-container">
  <header class="page-head">
    <div>
      <h1>Replication</h1>
      <p class="muted">
        {#if ds}The role and lag of <span class="mono">{ds}</span>. Replication covers its main
          branch.{:else}No dataset is chosen.{/if}
      </p>
    </div>
    <PageActions>
      <button class="btn" onclick={copy} disabled={!status}>
        <Icon name="copy" size={14} /> Copy status
      </button>
      <button class="btn" data-primary onclick={refresh} disabled={!ds}>
        <Icon name="refresh" size={14} /> Refresh
      </button>
    </PageActions>
  </header>

  {#if ds}
    <ReadNotice
      {phase}
      what="the replication status"
      error={read.error}
      at={read.at}
      busy={read.loading}
      unsupported="This server has no replication API. Update it to see or change replication here."
      onretry={refresh}
    />
  {:else if app.datasetsError}
    <div class="error-box" role="alert">
      <strong>Could not read the datasets.</strong>
      <span class="muted">{app.datasetsError}</span>
    </div>
  {:else}
    <p class="faint">
      {app.datasetsLoaded ? 'This server has no datasets.' : 'Loading the datasets…'}
    </p>
  {/if}

  <!-- a change of role or health is announced, the ticking ages are not -->
  <p class="sr-only" role="status" data-testid="announcement">
    {#if place && health}{TOPOLOGY_TEXT[place].label}. {health.label}.{/if}
  </p>

  {#if ds && status && place && health}
    <section class="panel" aria-labelledby="role-title">
      <div class="panel-head">
        <h2 id="role-title">Role and health</h2>
        <span class="badge" data-testid="role">{TOPOLOGY_TEXT[place].label}</span>
        <span class="badge {health.tone}" data-testid="health">{health.label}</span>
        <span class="spacer"></span>
        <span class="faint small">Read {fmtTime(new Date(read.at).toISOString())}</span>
      </div>
      <div class="panel-body body">
        <p>{TOPOLOGY_TEXT[place].detail} {health.detail}</p>
        {#if status.lastError}
          <div class="error-box"><strong>Last error</strong> {status.lastError}</div>
        {/if}
        <dl class="figures">
          {#if status.role === 'replica'}
            <div>
              <dt>Lag</dt>
              <dd>{lagText(status)}</dd>
            </div>
            <div>
              <dt>Applied commit</dt>
              <dd>{fmtInt(status.applied)}</dd>
            </div>
            <div>
              <dt>Primary’s head</dt>
              <dd>{status.primaryHead == null ? 'Unknown' : fmtInt(status.primaryHead)}</dd>
            </div>
            <div>
              <dt>Last contact</dt>
              <dd>{contactAge == null ? 'None yet' : `${fmtDuration(contactAge / 1000)} ago`}</dd>
            </div>
          {:else}
            <div>
              <dt>Head commit</dt>
              <dd>{fmtInt(status.head?.seq)}</dd>
            </div>
            <div>
              <dt>Known replicas</dt>
              <dd>{fmtInt(status.followers?.length ?? 0)}</dd>
            </div>
            <div>
              <dt>Open captures</dt>
              <dd>{fmtInt(status.captures?.length ?? 0)}</dd>
            </div>
          {/if}
        </dl>
        <dl class="facts">
          {#if status.primary}
            <dt>Primary</dt>
            <dd class="mono">{status.primary.url}, dataset {status.primary.dataset}</dd>
          {/if}
          {#if status.role === 'replica'}
            <dt>Limits</dt>
            <dd>
              {[
                status.maxLagCommits != null ? `${fmtInt(status.maxLagCommits)} commits` : '',
                status.maxLagSeconds != null ? `${fmtDuration(status.maxLagSeconds)} of lag` : '',
                status.maxContactAgeMs != null
                  ? `${fmtDuration(status.maxContactAgeMs / 1000)} without contact`
                  : '',
              ]
                .filter(Boolean)
                .join(', ') || 'None reported'}
            </dd>
          {/if}
          {#if status.head}
            <dt>{status.role === 'replica' ? 'Last synced commit' : 'Head'}</dt>
            <dd>
              Commit {fmtInt(status.head.seq)} ({status.head.kind}), {fmtTime(
                status.head.timestamp,
              )}, {fmtInt(status.head.quads)} quads
            </dd>
          {/if}
          {#if status.datasetId}
            <dt>Dataset ID</dt>
            <dd class="mono">{status.datasetId}</dd>
          {/if}
          {#each status.lineage ?? [] as l (l.id)}
            <dt>Promoted from</dt>
            <dd>
              <span class="mono">{l.id}</span> at commit {fmtInt(l.end)}, {fmtTime(l.promoted)}
            </dd>
          {/each}
        </dl>
      </div>
    </section>

    {#if status.role === 'primary' || status.followers?.length}
      <section class="panel" aria-labelledby="replicas-title">
        <div class="panel-head">
          <h2 id="replicas-title">Replicas</h2>
          <span class="count-badge">{fmtInt(status.followers?.length ?? 0)}</span>
        </div>
        {#if followers.rows.length}
          <div class="scroll-x">
            <table class="data">
              <thead>
                <tr>
                  <th>Replica</th><th>Address</th><th class="num">Applied commit</th>
                  <th class="num">Commits behind</th><th>Last seen</th>
                </tr>
              </thead>
              <tbody>
                {#each followers.rows as f (f.name)}
                  <tr>
                    <td class="mono">{f.name}</td>
                    <td class="mono">{f.address ?? 'Not reported'}</td>
                    <td class="num">{fmtInt(f.applied)}</td>
                    <td class="num">{fmtInt(f.lagCommits)}</td>
                    <td title={fmtTime(f.lastSeen)}>{fmtRelative(f.lastSeen, now)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
          {#if followers.hidden}
            <p class="note">
              Showing {fmtInt(followers.rows.length)} of {fmtInt(status.followers?.length)}, the
              furthest behind first.
              <button class="btn sm" onclick={() => (allFollowers = true)}>Show all</button>
            </p>
          {/if}
          <p class="note faint">
            Each position is the one the replica last reported. The server forgets a replica that
            stays away.
          </p>
        {:else}
          <p class="panel-body faint">No replica has contacted this dataset recently.</p>
        {/if}
      </section>
    {/if}

    {#if status.captures?.length || status.holds?.length}
      <section class="panel" aria-labelledby="captures-title">
        <div class="panel-head"><h2 id="captures-title">Captures and holds</h2></div>
        <ul class="panel-body plain">
          {#each status.captures ?? [] as c (c.id)}
            <li>
              Capture <span class="mono">{c.id}</span> at commit {fmtInt(c.commit)}, {fmtInt(
                c.files,
              )} files, expires {fmtTime(c.expires)}
            </li>
          {/each}
          {#each status.holds ?? [] as h, i (i)}
            <li>Retained history held by <span class="mono">{h}</span></li>
          {/each}
        </ul>
      </section>
    {/if}

    <section class="panel" aria-labelledby="actions-title">
      <div class="panel-head"><h2 id="actions-title">Actions</h2></div>
      <div class="panel-body">
        {#if admin}
          {#key ds}
            {@const name = ds}
            <ReplicationControls
              ds={name}
              {status}
              current={phase === 'ready'}
              onchanged={() => changed(name)}
            />
          {/key}
        {:else if !auth.loaded}
          <p class="faint">Checking your permissions…</p>
        {:else}
          <p class="faint">Changing replication needs the server-admin permission.</p>
        {/if}
      </div>
    </section>
  {/if}
</div>

<style>
  p {
    margin: 0;
  }
  .small {
    font-size: var(--fs-sm);
  }
  .body {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  .facts {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: var(--sp-1) var(--sp-4);
    margin: 0;
  }
  .facts dt {
    color: var(--text-2);
  }
  .facts dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .scroll-x {
    overflow-x: auto;
  }
  .note {
    padding: var(--sp-2) 14px;
    border-top: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .plain {
    display: grid;
    gap: var(--sp-1);
    margin: 0;
    list-style: none;
    overflow-wrap: anywhere;
  }
  @media (max-width: 600px) {
    .facts {
      grid-template-columns: minmax(0, 1fr);
    }
    .facts dd {
      margin-bottom: var(--sp-2);
    }
  }
</style>
