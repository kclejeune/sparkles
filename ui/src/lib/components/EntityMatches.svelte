<script lang="ts">
  // The possible matches of a dataset's matching policies, for a person to decide. Every
  // decision names the commit it was read at, and the list is read again after each one.
  import { onDestroy, untrack } from 'svelte';
  import * as api from '$lib/api';
  import { toasts } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { splitTarget } from '$lib/branches';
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
    scope,
    onopen,
  }: {
    /** The dataset, or a branch of it as `name@branch`. */
    ds: string;
    prefixes: PrefixMap;
    canWrite?: boolean;
    /**
     * The commit or graph that the page around this view is limited to. The review always
     * reads the head and every graph of the policy, so it says so, and a page of an earlier
     * commit records no decision.
     */
    scope?: { at?: string; graph?: string };
    onopen?: (iri: string) => void;
  } = $props();

  let policies = $state.raw<MatchPolicy[]>([]);
  let chosen = $state<string | null>(null);
  let page = $state.raw<MatchPage | null>(null);
  /** The choice that `page` answers. Its policy differs when the chosen one is gone. */
  let answered = $state<string | null>(null);
  let loading = $state(true);
  let error = $state<string | null>(null);
  let showDecided = $state(false);
  let acting = $state.raw<{ proposal: string; disposition: Disposition } | null>(null);
  let failed = $state<{ proposal: string; message: string } | null>(null);
  const runs = new LatestRun();
  let closed = false;
  onDestroy(() => {
    closed = true;
    runs.abortAll();
  });

  const name = $derived(splitTarget(ds).name);
  /** The confirmed admin whose data this is. Nothing read for one outlives their access. */
  const reader = $derived(auth.readerOf(name, 'admin'));
  const past = $derived(!!scope?.at && scope.at !== 'head');
  /** Another policy was chosen, and the page still shows the matches of the last one. */
  const switching = $derived(answered !== chosen);

  function clear() {
    runs.abortAll();
    policies = [];
    page = null;
    chosen = null;
    answered = null;
    acting = null;
    failed = null;
    error = null;
    loading = true;
  }

  /** Read the list from its start, and on until it holds `rows` rows again. */
  async function load(target: string, wanted: string | null, settled: boolean, rows = 0) {
    const owns = runs.claim('matches');
    const signal = runs.signal('matches');
    loading = true;
    error = null;
    let discovering = true;
    try {
      const found = await matchPolicies(target, signal);
      discovering = false;
      if (!owns()) return;
      const policy = found.find((p) => p.name === wanted) ?? found[0];
      let next = policy ? await readMatches(target, policy, { settled, signal }) : null;
      while (owns() && next?.next != null && next.next < rows)
        next = await readMatches(target, next.policy, { settled, after: next, signal });
      if (!owns()) return;
      policies = found;
      page = next;
      answered = wanted;
    } catch (e) {
      if (!owns() || isAbort(e)) return;
      page = null;
      policies = [];
      const status = e instanceof api.ApiError ? e.status : 0;
      error =
        discovering && (status === 404 || status === 501)
          ? UNAVAILABLE
          : status === 401 || status === 403
            ? NEEDS_ADMIN
            : api.errorMessage(e);
    } finally {
      if (owns()) loading = false;
    }
  }
  const UNAVAILABLE = 'Entity matching is not available on this server.';
  const NEEDS_ADMIN = 'Reading the matching policies needs admin access to this dataset.';

  async function more() {
    const after = page;
    if (after?.next == null || loading) return;
    const owns = runs.claim('matches');
    const signal = runs.signal('matches');
    loading = true;
    try {
      const next = await readMatches(ds, after.policy, { settled: after.settled, after, signal });
      if (owns()) page = next;
    } catch (e) {
      if (owns() && !isAbort(e)) toasts.error('Could not read more matches', e);
    } finally {
      if (owns()) loading = false;
    }
  }

  // before the page is drawn, so that no frame shows one caller's data to the next
  $effect.pre(() => {
    void ds;
    void reader;
    untrack(clear);
  });
  $effect(() => {
    if (reader === null) return;
    const [target, wanted, settled] = [ds, chosen, showDecided];
    untrack(() => {
      failed = null;
      void load(target, wanted, settled);
    });
    // a decision in flight goes on, since it does not belong to the list that was shown
    return () => runs.abort('matches');
  });

  const DONE = {
    accepted: 'Accepted the match',
    rejected: 'Rejected the match',
    needsEvidence: 'Deferred the match',
  } as const;

  async function record(match: EntityMatch, disposition: Disposition) {
    if (!page || acting || past || switching) return;
    const [target, read, wanted] = [ds, page, chosen];
    const here = () => !closed && target === ds;
    const held = auth.lease(name, 'write', here);
    if (!held) return;
    const mine = { proposal: match.proposal, disposition };
    /** The outcome belongs to this view and to the person who decided. */
    const ours = () => here() && held.mine();
    const reread = () =>
      reader === null ? undefined : load(target, chosen, showDecided, read.rows);
    acting = mine;
    failed = null;
    try {
      await decide(target, read, match, disposition, held.beforeSend);
      if (!ours()) return;
      toasts.push('success', DONE[disposition]);
      await reread();
    } catch (e) {
      if (!ours()) return;
      // another policy can list the same proposal, which this answer says nothing about
      if (chosen === wanted) failed = { proposal: match.proposal, message: api.errorMessage(e) };
      else toasts.error('Could not record the decision', e);
      // the dataset, the policy or the match moved on, so the next answer needs a new read
      if (e instanceof api.ApiError && e.status === 409) await reread();
    } finally {
      // only its own mark, since a new caller can have started another decision
      if (acting === mine) acting = null;
    }
  }
</script>

<section class="matches" aria-label="Entity matches">
  {#if reader === null && (auth.error !== null || !auth.can(name, 'admin'))}
    <div class="error-box">{auth.error ?? NEEDS_ADMIN}</div>
  {:else if error === UNAVAILABLE}
    <p class="faint">{error}</p>
  {:else if error}
    <div class="error-box">{error}</div>
  {:else if loading && !page}
    <p class="faint"><span class="spinner"></span> Loading matches…</p>
  {:else if !page}
    <p class="faint">
      This dataset has no matching policy, so there are no entity matches to review.
    </p>
  {:else}
    <p class="scope small" role="note">
      Live review of the policy {page.policy.name} at the head of {ds}, read at commit {page.commit}.
      {#if scope?.graph || past}
        The page is limited to {[scope?.graph, past ? scope?.at : null]
          .filter(Boolean)
          .join(' at ')}. That limit does not apply to entity matches{past
          ? ', and no decision can be recorded until the page shows the head'
          : ''}.
      {/if}
    </p>
    <div class="bar">
      {#if policies.length > 1}
        <div class="segmented" role="group" aria-label="Matching policy">
          {#each policies as p (p.name)}<button
              aria-pressed={p.name === (chosen ?? page.policy.name)}
              onclick={() => (chosen = p.name)}>{p.name}</button
            >{/each}
        </div>
      {/if}
      <label class="row small"
        ><input type="checkbox" bind:checked={showDecided} /> Show decided</label
      >
    </div>
    {#each page.matches as m (m.proposal)}
      <EntityMatchCard
        match={m}
        statements={page.statements}
        {prefixes}
        canWrite={canWrite && !past && !switching && acting === null}
        busy={acting?.proposal === m.proposal ? acting.disposition : null}
        error={failed?.proposal === m.proposal ? failed.message : null}
        ondecide={(d) => void record(m, d)}
        {onopen}
      />
    {:else}
      <p class="faint">
        {page.settled ? 'This policy has no matches.' : 'No matches are waiting for a decision.'}
      </p>
    {/each}
    {#if page.truncated}<p class="faint small">
        The comparisons are incomplete. More statements exist than were read.
      </p>{/if}
    {#if page.next != null}<div>
        <button class="btn sm" disabled={loading} onclick={() => void more()}
          >{#if loading}<span class="spinner"></span>{/if}Load more</button
        >
      </div>{/if}
  {/if}
</section>

<style>
  .matches {
    display: grid;
    gap: var(--sp-3);
    min-width: 0;
  }
  .scope {
    margin: 0;
    color: var(--text-2);
  }
  .bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-3);
  }
</style>
