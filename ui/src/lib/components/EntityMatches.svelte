<script lang="ts">
  // The possible matches of a dataset's matching policies, for a person to decide. Every
  // decision names the commit it was read at, and the list is read again after each one.
  import * as api from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import {
    decide,
    matchPolicies,
    readMatches,
    type Disposition,
    type EntityMatch,
    type MatchPage,
    type MatchPolicy,
  } from '$lib/entity-resolution';
  import type { PrefixMap } from '$lib/rdf';
  import { isAbort, LatestRun } from '$lib/supersede';
  import EntityMatchCard from './EntityMatchCard.svelte';

  let {
    ds,
    prefixes,
    canWrite = true,
    onopen,
  }: {
    /** The dataset, or a branch of it as `name@branch`. */
    ds: string;
    prefixes: PrefixMap;
    canWrite?: boolean;
    onopen?: (iri: string) => void;
  } = $props();

  let policies = $state.raw<MatchPolicy[]>([]);
  let chosen = $state<string | null>(null);
  let page = $state.raw<MatchPage | null>(null);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let showDecided = $state(false);
  let acting = $state<{ proposal: string; disposition: Disposition } | null>(null);
  let failed = $state<{ proposal: string; message: string } | null>(null);
  const runs = new LatestRun();

  async function load(target: string, name: string | null) {
    const owns = runs.claim('matches');
    const signal = runs.signal('matches');
    loading = true;
    error = null;
    try {
      const found = await matchPolicies(target, signal);
      if (!owns()) return;
      const policy = found.find((p) => p.name === name) ?? found[0];
      const next = policy ? await readMatches(target, policy, signal) : null;
      if (!owns()) return;
      policies = found;
      page = next;
    } catch (e) {
      if (!owns() || isAbort(e)) return;
      page = null;
      policies = [];
      const status = e instanceof api.ApiError ? e.status : 0;
      error =
        status === 404
          ? 'Entity matching is not available on this server.'
          : status === 401 || status === 403
            ? 'Reading the matching policies needs admin access to this dataset.'
            : api.errorMessage(e);
    } finally {
      if (owns()) loading = false;
    }
  }

  $effect(() => {
    void load(ds, chosen);
    return () => runs.abortAll();
  });

  const settled = (m: EntityMatch) =>
    m.decision?.disposition === 'accepted' || m.decision?.disposition === 'rejected';
  const shown = $derived(page?.matches.filter((m) => showDecided || !settled(m)) ?? []);
  const DONE = {
    accepted: 'Merged the entities',
    rejected: 'Kept the entities separate',
    needsEvidence: 'Deferred the match',
  } as const;

  async function record(match: EntityMatch, disposition: Disposition) {
    if (!page || acting) return;
    const [target, read] = [ds, page];
    const owns = runs.claim('decide');
    acting = { proposal: match.proposal, disposition };
    failed = null;
    try {
      await decide(target, read, match, disposition);
      if (!owns()) return;
      toasts.push('success', DONE[disposition]);
      await load(target, chosen);
    } catch (e) {
      if (!owns()) return;
      failed = { proposal: match.proposal, message: api.errorMessage(e) };
      // the dataset, the policy or the match moved on, so the next answer needs a new read
      if (e instanceof api.ApiError && e.status === 409) await load(target, chosen);
    } finally {
      if (owns()) acting = null;
    }
  }
</script>

<section class="matches" aria-label="Entity matches">
  {#if error}
    <div class="error-box">{error}</div>
  {:else if loading && !page}
    <p class="faint"><span class="spinner"></span> Loading matches…</p>
  {:else if !page}
    <p class="faint">
      This dataset has no matching policy, so there are no entity matches to review.
    </p>
  {:else}
    <div class="bar">
      {#if policies.length > 1}
        <div class="segmented" role="group" aria-label="Matching policy">
          {#each policies as p (p.name)}<button
              aria-pressed={p.name === page.policy.name}
              onclick={() => (chosen = p.name)}>{p.name}</button
            >{/each}
        </div>
      {/if}
      <span class="faint small">Read at commit {page.commit}</span>
      <label class="row small"
        ><input type="checkbox" bind:checked={showDecided} /> Show decided</label
      >
    </div>
    {#each shown as m (m.proposal)}
      <EntityMatchCard
        match={m}
        statements={page.statements}
        {prefixes}
        {canWrite}
        busy={acting?.proposal === m.proposal ? acting.disposition : null}
        error={failed?.proposal === m.proposal ? failed.message : null}
        ondecide={(d) => void record(m, d)}
        {onopen}
      />
    {:else}
      <p class="faint">No matches are waiting for a decision.</p>
    {/each}
    {#if page.truncated}<p class="faint small">
        The list is incomplete. More matches or statements exist than were read.
      </p>{/if}
  {/if}
</section>

<style>
  .matches {
    display: grid;
    gap: var(--sp-3);
    min-width: 0;
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-3);
  }
</style>
