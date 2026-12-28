<script lang="ts">
  // The upstream state of a resource: its schedule, the last check and the version that a
  // check proposes. The server keeps the last check only, so the panel shows no longer
  // history than that.
  import { sourceLeases } from '$lib/source-leases.svelte';
  import type { Lease } from '$lib/auth.svelte';
  import type { SourceAction } from '$lib/sources-api';
  import { untrack } from 'svelte';
  import { fmtBytes, fmtCount, fmtRelative, fmtTime } from '$lib/format';
  import { poll } from '$lib/poll';
  import { DatasetRead } from '$lib/read-state.svelte';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { startSourceTask } from '$lib/source-tasks.svelte';
  import {
    allows,
    CHECK_RESULTS,
    INTERVALS,
    intervalText,
    scheduleDraft,
    scheduleInput,
    sourceError,
    urlProblem,
  } from '$lib/sources';
  import {
    addVersion,
    checkSource,
    readSchedule,
    writeSchedule,
    type Resource,
    type SourceSchedule,
  } from '$lib/sources-api';
  import Modal from '$components/Modal.svelte';
  import ReadNotice from '$components/ReadNotice.svelte';

  const lease = sourceLeases();
  let { resource }: { resource: Resource } = $props();
  const id = $derived(resource.id);

  const POLL_MS = 30_000;
  const MAX_MS = 300_000;
  const read = new DatasetRead<SourceSchedule>(
    (key, signal, retry) => readSchedule(key, { signal, retry }),
    2 * MAX_MS,
  );
  $effect(() => {
    const key = id;
    void sourceCatalog.epoch;
    return untrack(() => {
      const p = poll(
        async (retry) => {
          const before = JSON.stringify(read.data);
          await read.load(key, retry);
          if (read.error) sourceCatalog.noteFailure(read.error);
          return JSON.stringify(read.data) !== before;
        },
        { interval: POLL_MS, maxIdle: MAX_MS },
      );
      return () => {
        p.stop();
        read.stop();
      };
    });
  });

  const s = $derived(read.ds === id ? read.data : null);
  const last = $derived(s?.lastCheck ?? null);
  const proposal = $derived(s?.proposal ?? null);
  const hops = $derived(
    proposal ? (Object.values(proposal.hops ?? {}) as unknown[]).flat().map(String) : [],
  );

  let busy = $state(false);
  let error = $state<string | null>(null);
  async function act(
    action: SourceAction,
    run: (access: Lease) => Promise<unknown>,
  ): Promise<boolean> {
    if (busy) return false;
    const access = lease(() => sourceCatalog.permits([id], action));
    if (!access) return false;
    busy = true;
    error = null;
    try {
      await run(access);
      return access.stands();
    } catch (e) {
      if (!access.stands()) return false;
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
      return false;
    } finally {
      busy = false;
    }
  }
  const check = () =>
    act('check', (access) => {
      const key = id;
      return startSourceTask(
        [key],
        'check',
        (send) => checkSource(key, send),
        undefined,
        access.beforeSend,
      );
    });
  const accept = () =>
    act('add-version', async (access) => {
      if (!proposal) return;
      await addVersion(id, proposal.version, access.beforeSend);
      if (access.stands()) await sourceCatalog.changed();
    });

  let editing = $state(false);
  let draft = $state(scheduleDraft(null));
  const maySchedule = $derived(allows(resource, 'schedule'));
  $effect(() => {
    if (!maySchedule) editing = false;
  });
  function edit() {
    draft = scheduleDraft(s);
    error = null;
    editing = true;
  }
  /** A schedule set elsewhere can have an interval that the list does not offer. */
  const intervals = $derived(
    INTERVALS.some((i) => i.seconds === draft.interval)
      ? INTERVALS
      : [...INTERVALS, { label: intervalText(draft.interval), seconds: draft.interval }],
  );
  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (draft.watch !== 'version') {
      const problem = urlProblem(draft.url, sourceCatalog.admin);
      if (problem) return void (error = problem);
    }
    const saved = await act('schedule', async (access) => {
      await writeSchedule(id, scheduleInput(draft), access.beforeSend);
    });
    if (!saved) return;
    editing = false;
    await read.load(id);
  }
</script>

<section class="panel" aria-labelledby="upstream-title">
  <div class="panel-head">
    <h2 id="upstream-title">Upstream</h2>
    {#if last}<span class="badge {CHECK_RESULTS[last.result].tone}" data-testid="check-result"
        >{CHECK_RESULTS[last.result].label}</span
      >{/if}
    <span class="spacer"></span>
    {#if s && maySchedule}
      <button class="btn sm" onclick={edit}>Edit schedule</button>
    {/if}
    {#if allows(resource, 'check')}
      <button class="btn sm" disabled={busy} onclick={check}>Check now</button>
    {/if}
  </div>
  <div class="panel-body body">
    <ReadNotice
      phase={read.phase(Date.now())}
      what="the check schedule"
      error={read.error}
      at={read.at}
      busy={read.loading}
      unsupported="The server reports no upstream state for this resource."
      onretry={() => void read.load(id)}
    />
    {#if error && !editing}<div class="error-box" role="alert">{error}</div>{/if}
    {#if s}
      <dl class="facts">
        <div>
          <dt>Last check</dt>
          <dd>
            {#if last}
              <span title={fmtTime(last.at)}>{fmtRelative(last.at)}</span>{#if last.message}.
                {last.message}{/if}
            {:else}Never{/if}
          </dd>
        </div>
        <div>
          <dt>Schedule</dt>
          <dd>
            {intervalText(s.intervalSeconds)}{#if s.creator}, as
              <span class="mono">{s.creator}</span>{/if}
          </dd>
        </div>
        {#if s.nextCheck}
          <div>
            <dt>Next check</dt>
            <dd>{fmtTime(s.nextCheck)}</dd>
          </div>
        {/if}
        <div>
          <dt>Watches</dt>
          <dd>
            {#if s.watch}<span class="mono">{s.watch.url}</span>{#if s.watch.entry}, entry
                <span class="mono">{s.watch.entry}</span>{/if}{:else}The files of the current
              version{/if}
          </dd>
        </div>
        <div>
          <dt>New versions</dt>
          <dd>{s.promote ? 'Added by scheduled checks' : 'Proposed for review'}</dd>
        </div>
        <div>
          <dt>Fetched today</dt>
          <dd>{fmtBytes(s.fetchedToday)} of {fmtBytes(s.dailyLimit)}</dd>
        </div>
      </dl>
      {#if s.failures}
        <p class="bad">
          {fmtCount(s.failures, 'check')} in a row failed{#if s.retryAt}, and the next one waits
            until {fmtTime(s.retryAt)}{/if}.
        </p>
      {/if}
      {#if proposal}
        <div class="proposal" data-testid="proposal">
          <h3>Proposed version <span class="mono">{proposal.version.version}</span></h3>
          <ul>
            {#each proposal.version.distributions ?? [] as d, i (i)}
              <li>
                <span class="mono">{d.url}</span>
                {#if d.byteSize != null}({fmtBytes(d.byteSize)}){/if}
                {#if d.sha256}<span class="mono faint">{d.sha256}</span>{/if}
              </li>
            {/each}
          </ul>
          <p class="faint">
            Found {fmtRelative(proposal.at)}. The digest is of the bytes that arrived, and no
            publisher pinned it.
          </p>
          {#if hops.length > 1}
            <details>
              <summary>Requests that led to it</summary>
              <ol>
                {#each hops as h, i (i)}<li class="mono">{h}</li>{/each}
              </ol>
            </details>
          {/if}
          {#if proposal.blocked}<p class="bad">Not added automatically: {proposal.blocked}</p>{/if}
          {#if allows(resource, 'add-version')}
            <div>
              <button class="btn primary sm" disabled={busy} onclick={accept}
                >Add this version</button
              >
            </div>
          {/if}
        </div>
      {/if}
    {/if}
  </div>
</section>

{#if editing && maySchedule}
  <Modal
    open
    title="Check schedule of {id}"
    width={520}
    onclose={() => (editing = false)}
    closeDisabled={busy}
  >
    <form id="edit-schedule" onsubmit={save}>
      <label class="field"
        >Check
        <select class="select" bind:value={draft.interval}>
          {#each intervals as i (i.label)}<option value={i.seconds}>{i.label}</option>{/each}
        </select></label
      >
      <label class="field"
        >Watch
        <select class="select" bind:value={draft.watch}>
          <option value="version">The files of the current version</option>
          <option value="file">Another file</option>
          <option value="registry">An entry of a registry document</option>
        </select></label
      >
      {#if draft.watch !== 'version'}
        <label class="field"
          >{draft.watch === 'file' ? 'File URL' : 'Document URL'}
          <input class="input mono" bind:value={draft.url} required /></label
        >
      {/if}
      {#if draft.watch === 'registry'}
        <label class="field"
          >Document format
          <select class="select" bind:value={draft.kind}>
            <option value="obo-foundry">OBO Foundry registry</option>
            <option value="bioregistry">Bioregistry</option>
            <option value="lov">Linked Open Vocabularies</option>
            <option value="ckan">CKAN</option>
            <option value="databus">Databus</option>
            <option value="dcat">DCAT</option>
          </select></label
        >
        <label class="field"
          >Entry <input class="input mono" bind:value={draft.entry} required /></label
        >
      {/if}
      <label class="form-row"
        ><input type="checkbox" bind:checked={draft.promote} /> Add new versions without review</label
      >
      <p class="faint">
        Scheduled checks run with your access and stop when you lose write access to the source. A
        file that any request reached over plain HTTP always waits for review.
      </p>
    </form>
    {#if error}<div class="error-box" role="alert">{error}</div>{/if}
    {#snippet actions()}
      <button class="btn" onclick={() => (editing = false)} disabled={busy}>Cancel</button>
      <button class="btn primary" form="edit-schedule" disabled={busy}>Save schedule</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .body,
  form {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 14rem), 1fr));
    gap: var(--sp-3);
    margin: 0;
  }
  dt {
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .proposal {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-2);
    padding: var(--sp-3);
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
  }
  h3 {
    margin: 0;
    font-size: var(--fs-md);
  }
  p {
    margin: 0;
    font-size: var(--fs-sm);
  }
  ul,
  ol {
    margin: 0;
    padding-left: var(--sp-5);
  }
  li {
    overflow-wrap: anywhere;
  }
  .bad {
    color: var(--danger);
  }
</style>
