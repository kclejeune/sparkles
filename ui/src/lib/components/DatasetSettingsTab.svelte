<script lang="ts">
  // The dataset page's Settings tab (C19 §10): a section for each settings kind of the
  // dataset, and in the memory section the state of memory maintenance with its Run now
  // buttons. Everyone who can read the dataset sees the tab; admins of the dataset change
  // the settings and run maintenance.
  import { onDestroy } from 'svelte';
  import { errorMessage, routeMissing } from '$lib/api';
  import {
    latestOf,
    maintenanceStatus,
    type MaintenanceJob as Job,
    type MaintenanceStatus,
  } from '$lib/maintenance';
  import * as review from '$lib/review-api';
  import { DATASET_KINDS, datasetKindUrl } from '$lib/settings';
  import { DATASET_FIELDS, KIND_TITLES } from '$lib/settings-fields';
  import Icon from './Icon.svelte';
  import MaintenanceJob from './MaintenanceJob.svelte';
  import PanelBoundary from './PanelBoundary.svelte';
  import PrefixesSettings from './PrefixesSettings.svelte';
  import SettingsKindPanel from './SettingsKindPanel.svelte';

  let {
    name,
    canAdmin = false,
    readOnly = false,
    branch = null,
  }: {
    name: string;
    canAdmin?: boolean;
    /** The server is read-only (settings still change; maintenance does not). */
    readOnly?: boolean;
    /** The branch the page shows: settings belong to the dataset, not a branch. */
    branch?: string | null;
  } = $props();

  /** Null on a server without memory maintenance, whose memory section shows no jobs. */
  let maintenance = $state<MaintenanceStatus | null>(null);
  /** Why the state could not be read; the last one read stays shown. */
  let maintenanceError = $state<string | null>(null);
  /** The newest pass of each job, in full (a task list holds only a summary of results). */
  let last = $state<Partial<Record<Job, review.IngestTask>>>({});
  let ctl: AbortController | null = null;
  onDestroy(() => ctl?.abort());

  async function loadMaintenance() {
    ctl?.abort();
    const c = new AbortController();
    ctl = c;
    const ds = name;
    try {
      const [m, l] = await Promise.all([
        maintenanceStatus(ds, c.signal),
        review.ingestTasks(ds, c.signal).catch(() => null),
      ]);
      if (c.signal.aborted) return;
      maintenance = m;
      maintenanceError = null;
      const tasks = l?.tasks ?? [];
      const found: Partial<Record<Job, review.IngestTask>> = {};
      for (const job of ['consolidation', 'retention'] as const) {
        // the newest pass the server still knows, else the last scheduled one
        const id = latestOf(tasks, job)?.id ?? m[job].lastTask;
        const t = id ? await review.ingestTask(ds, id, 0, c.signal).catch(() => null) : null;
        if (t) found[job] = t;
      }
      if (!c.signal.aborted) last = found;
    } catch (e) {
      if (c.signal.aborted) return;
      const missing = routeMissing(e);
      if (missing) maintenance = null;
      maintenanceError = missing ? null : errorMessage(e);
    }
  }

  $effect(() => {
    void name;
    maintenance = null;
    maintenanceError = null;
    last = {};
    void loadMaintenance();
  });
</script>

<div class="settings-tab">
  <p class="intro faint">
    {#if canAdmin}
      Changes here override the server's settings file until reset.
    {:else}
      <Icon name="lock" size={12} /> You need admin access to this dataset to change these settings.
    {/if}
    {#if branch}
      Settings belong to the dataset and apply to every branch.
    {/if}
  </p>
  {#each DATASET_KINDS as kind (kind)}
    <PanelBoundary title={KIND_TITLES[kind].title}>
      <SettingsKindPanel
        title={KIND_TITLES[kind].title}
        text={KIND_TITLES[kind].text}
        url={datasetKindUrl(name, kind)}
        fields={DATASET_FIELDS[kind]}
        canEdit={canAdmin}
        onchange={kind === 'memory' && (maintenance || maintenanceError)
          ? () => void loadMaintenance()
          : undefined}
      >
        {#snippet groupExtra(group: string)}
          {#if kind === 'memory' && maintenanceError !== null && group === 'Consolidation'}
            <p class="error-box" role="alert">
              <strong>Could not read the state of memory maintenance.</strong>
              {maintenanceError}
              <button class="btn sm" type="button" onclick={() => void loadMaintenance()}
                >Retry</button
              >
            </p>
          {/if}
          {#if kind === 'memory' && maintenance && (group === 'Consolidation' || group === 'Retention')}
            {@const job = group === 'Consolidation' ? 'consolidation' : 'retention'}
            <MaintenanceJob
              ds={name}
              {job}
              entry={maintenance[job]}
              last={last[job] ?? null}
              {canAdmin}
              {readOnly}
              onchanged={loadMaintenance}
            />
          {/if}
        {/snippet}
      </SettingsKindPanel>
    </PanelBoundary>
  {/each}
  <PanelBoundary title="Prefixes">
    <PrefixesSettings {name} canEdit={canAdmin} />
  </PanelBoundary>
</div>

<style>
  /* the kinds side by side once two fit, so a wide screen is used */
  .settings-tab {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 680px), 1fr));
    align-items: start;
    gap: 16px;
  }
  .intro {
    grid-column: 1 / -1;
    max-width: 90ch;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin: 0;
    font-size: var(--fs-sm);
  }
</style>
