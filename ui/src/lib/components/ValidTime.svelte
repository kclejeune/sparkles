<script lang="ts">
  import type { ReadonlyURL } from '$app/state';
  import { untrack } from 'svelte';
  import * as api from '$lib/api';
  import { splitTarget } from '$lib/branches';
  import {
    policies,
    projectValidity,
    temporalBody,
    temporalInputs,
    temporalLink,
    temporalSelection,
    type Candidate,
    type Policy,
    type Selection,
  } from '$lib/temporal';

  let { target, at, url }: { target: string; at: string; url: ReadonlyURL } = $props();
  // A reused page can receive another link through Back or Forward.
  // Only a change to its projection inputs should reset the editable fields.
  const inputs = $derived(temporalInputs(url.searchParams, target));
  const linked = $derived.by(() => {
    if (!inputs) return {};
    try {
      return { selection: temporalSelection(untrack(() => url.searchParams)) };
    } catch (e) {
      return { error: api.errorMessage(e) };
    }
  });
  const initial = $derived(linked.selection);
  let error = $derived(linked.error ?? '');
  let open = $derived(!!initial || !!linked.error);
  let selection = $derived<Selection | undefined>(initial);
  let start = $derived(initial?.start ?? '');
  let end = $derived(initial?.end ?? '');
  let interval = $derived(initial?.end !== undefined);
  let policy = $derived<Policy>(initial?.policy ?? 'all');
  let parameters = $derived(JSON.stringify(initial?.parameters ?? {}));
  let candidate = $derived<Candidate | undefined>(initial?.candidate);
  let choices = $derived<Candidate[]>(initial ? [initial.candidate] : []);
  let identity = $state.raw<{ datasetId: string; branchId: string }>();
  let result = $state.raw<Awaited<ReturnType<typeof projectValidity>>>();
  let loading = $state(false);
  let catalogError = $state('');

  $effect(() => {
    identity = undefined;
    if (!open) return;
    const pinned = initial;
    const { name, branch } = splitTarget(target);
    const ctl = new AbortController();
    const { signal } = ctl;
    catalogError = '';
    Promise.all([api.branches(name, signal), api.storedQueries(name, signal)])
      .then(([list, queries]) => {
        if (signal.aborted) return;
        const id = list.branches.find((b) => b.name === branch)?.id;
        if (!id) throw new Error('Branch unavailable.');
        if (pinned && (list.datasetId !== pinned.datasetId || id !== pinned.branchId))
          throw new Error('The recorded dataset or branch is unavailable.');
        identity = { datasetId: list.datasetId, branchId: id };
        const candidates = queries
          .filter((q) => !q.kind || q.kind.toUpperCase() === 'SELECT')
          .map((q) => ({ name: q.name, version: q.version.version, digest: q.version.digest }));
        const same = (a: Candidate, b: Candidate | undefined) =>
          a.name === b?.name && a.version === b.version && a.digest === b.digest;
        const previous = candidate;
        choices = pinned
          ? [pinned.candidate, ...candidates.filter((c) => !same(c, pinned.candidate))]
          : candidates;
        candidate = choices.find((c) => same(c, previous)) ?? choices[0];
      })
      .catch((e) => {
        if (!signal.aborted) catalogError = api.errorMessage(e);
      });
    return () => ctl.abort();
  });

  function apply() {
    if (!identity || !candidate) return;
    try {
      const next = {
        datasetId: identity.datasetId,
        branchId: identity.branchId,
        candidate,
        start,
        end: interval ? end : undefined,
        policy,
        parameters: JSON.parse(parameters),
      };
      temporalBody(next, at);
      selection = next;
    } catch (e) {
      selection = undefined;
      error = api.errorMessage(e);
    }
  }

  $effect(() => {
    result = undefined;
    loading = false;
    if (!open || !selection) return;
    const ctl = new AbortController();
    loading = true;
    error = '';
    projectValidity(target, at, selection, ctl.signal)
      .then((r) => {
        if (!ctl.signal.aborted) result = r;
      })
      .catch((e) => {
        if (!ctl.signal.aborted) error = api.errorMessage(e);
      })
      .finally(() => {
        if (!ctl.signal.aborted) loading = false;
      });
    return () => ctl.abort();
  });
</script>

<details bind:open class="small">
  <summary>Valid time</summary>
  <p>
    Check claim validity at the recorded state. An occurrence window describes when an event may
    have happened. It does not specify the event’s duration. This table leaves the current view
    unchanged.
  </p>
  <div class="fields">
    <label
      >Candidate SELECT
      <select class="select sm" bind:value={candidate}>
        {#each choices as c}
          <option value={c}>{c.name} · v{c.version}</option>
        {/each}
      </select>
    </label>
    <label>Parameters (JSON)<input class="input sm" bind:value={parameters} /></label>
    <label
      >Valid time
      <select class="select sm" bind:value={interval}>
        <option value={false}>Instant</option>
        <option value={true}>Interval</option>
      </select>
    </label>
    <label
      >{interval ? 'Start (inclusive)' : 'Instant with offset'}<input
        class="input sm"
        placeholder="2026-01-01T00:00:00Z"
        bind:value={start}
      /></label
    >
    {#if interval}
      <label
        >End (exclusive)<input
          class="input sm"
          placeholder="2026-02-01T00:00:00Z"
          bind:value={end}
        /></label
      >
    {/if}
    <label
      >Verdict policy
      <select class="select sm" bind:value={policy}>
        {#each Object.entries(policies) as [key, text]}<option value={key}>{text}</option>{/each}
      </select>
    </label>
    <button class="btn sm" disabled={!identity || !candidate} onclick={apply}>Check validity</button
    >
    {#if selection}<button
        class="btn sm"
        onclick={() => {
          selection = undefined;
          error = '';
        }}>{loading ? 'Cancel' : 'Clear projection'}</button
      >{/if}
  </div>
  {#if catalogError}<p role="alert">{catalogError}</p>
  {:else if identity && !choices.length}<p>No stored SELECT queries are available.</p>{/if}
  {#if error}<p role="alert">{error}</p>{/if}
  {#if selection}
    <p role="status">
      Recorded state {result ? 'commit ' + result.commit : at || 'head'} · Valid time {selection.end
        ? '[' + selection.start + ', ' + selection.end + ')'
        : selection.start} · {policies[selection.policy]} · {selection.candidate.name} v{selection
        .candidate.version}
      {#if loading}
        · Loading…{:else if result}
        · {result.rows.length} rows
        <a
          data-sveltekit-reload
          href={temporalLink(url, target, selection, result.commit, result.profileDigest)}
          >Link to this projection</a
        >
      {/if}
    </p>
  {/if}
  {#if result}
    <table>
      <caption>Claim validity</caption>
      <thead
        ><tr
          ><th>Claim</th><th>Verdict</th><th>Source revision</th><th>Interval</th><th>Reason</th
          ></tr
        ></thead
      >
      <tbody
        >{#each result.rows as row}
          <tr
            ><td>{row.bindings.claim ?? '—'}</td><td>{row.temporalVerdict}</td><td
              >{row.sourceRevision ?? '—'}</td
            >
            <td>{row.interval ?? '—'}</td><td>{row.reason ?? '—'}</td></tr
          >
        {/each}</tbody
      >
    </table>
  {/if}
</details>

<style>
  details {
    padding: 6px 12px;
    border-bottom: 1px solid var(--border);
    max-height: 36vh;
    overflow: auto;
    background: var(--surface);
  }
  summary {
    cursor: pointer;
    font-weight: 600;
  }
  .fields {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    align-items: end;
  }
  label {
    display: grid;
    gap: 4px;
    min-width: 0;
  }
  input,
  select {
    max-width: 100%;
  }
  th,
  td {
    padding: 4px 8px;
    text-align: left;
    vertical-align: top;
    overflow-wrap: anywhere;
  }
  a {
    margin-left: 8px;
  }
</style>
