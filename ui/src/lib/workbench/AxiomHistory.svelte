<script lang="ts">
  import { onDestroy } from 'svelte';
  import * as api from '$lib/api';
  import { entityCommitDiff, type Selection, type EntityDiff } from '$lib/ontology';
  let {
    target,
    sel,
    iri,
    commit,
    readonly,
    revert,
  }: {
    target: string;
    sel: Selection;
    iri: string;
    commit: number;
    readonly: boolean;
    revert: (seq: number) => void;
  } = $props();
  let busy = $state(false);
  let started = $state(false);
  let next = $state<number | null>(null);
  let rows = $state.raw<{ seq: number; title: string; diff?: EntityDiff; error?: string }[]>([]);
  let error = $state('');
  let checked = $state(0);
  const ctl = new AbortController();
  onDestroy(() => ctl.abort());
  // The change feed only indexes direct references. Compare adjacent revisions
  // under the entity filter, including commits with no direct mentions.
  async function load() {
    if (busy) return;
    busy = true;
    error = '';
    try {
      const { signal } = ctl;
      const page = await api.commits(target, { before: next ?? commit + 1, limit: 10, signal });
      const batch: typeof rows = [];
      for (const c of page.commits) {
        if (signal.aborted) return;
        if (!c.seq || c.seq > commit) continue;
        const entry = { seq: c.seq, title: c.message || c.kind };
        try {
          const diff = await entityCommitDiff(target, sel, iri, c.seq, 100, signal);
          if (diff.addedCount || diff.removedCount) batch.push({ ...entry, diff });
        } catch (e) {
          if (signal.aborted) return;
          batch.push({ ...entry, error: api.errorMessage(e) });
        }
      }
      rows = [...rows, ...batch];
      checked += page.commits.length;
      next = page.next ? (page.commits.at(-1)?.seq ?? null) : null;
      started = true;
    } catch (e) {
      if (!ctl.signal.aborted) error = api.errorMessage(e);
    } finally {
      busy = false;
    }
  }
</script>

<details
  ontoggle={(e) => {
    if (e.currentTarget.open && !started) void load();
  }}
>
  <summary>Compare axiom history including blank nodes</summary>
  <p class="muted">
    Checks ten retained commits at a time, including restrictions and annotated axioms. Changes that
    name the entity directly also appear below.
  </p>
  {#each rows as row (row.seq)}
    <details>
      <summary>Commit {row.seq} · {row.title}{row.error ? ' · unavailable' : ''}</summary>
      {#if row.error}<p>{row.error}</p>
      {:else if row.diff}
        {#each row.diff.removed as a, i (i)}<p class="mono">− {a.ofn}</p>{/each}
        {#each row.diff.added as a, i (i)}<p class="mono">+ {a.ofn}</p>{/each}
        {#if row.diff.truncated}<p>The server truncated these changes.</p>{/if}
        {#if !readonly}<button class="btn sm" onclick={() => revert(row.seq)}
            >Revert commit {row.seq}</button
          >{/if}
      {/if}
    </details>
  {/each}
  {#if error}<p role="alert">{error}</p>{/if}
  <p role="status">{busy ? 'Comparing axioms…' : checked + ' commits checked.'}</p>
  {#if next != null || error}<button class="btn" disabled={busy} onclick={load}
      >{error ? 'Retry' : 'Check older commits'}</button
    >{/if}
</details>

<style>
  details {
    overflow-wrap: anywhere;
    margin-block: var(--sp-2);
  }
</style>
