<script lang="ts">
  // Marks an answer or a community report as stale once the graph has changed after the commit
  // it was made from. It claims nothing when the server does not say how far the graph is.
  import { untrack } from 'svelte';
  import * as api from '$lib/api';
  import { app } from '$lib/app.svelte';
  import { auth } from '$lib/auth.svelte';
  import { MAIN, onBranch } from '$lib/branches';
  import {
    currentReports,
    reportFreshness,
    reportsFreshness,
    sharedReports,
  } from '$lib/citation-trace.svelte';
  import type { CitedReport } from '$lib/citations';
  import { fmtInt } from '$lib/format';
  import { freshness, sharedGraphHead, sharedRead, type GraphHead } from '$lib/graph-head';
  import { poll } from '$lib/poll';
  import { LatestRun } from '$lib/supersede';

  let {
    ds,
    branch = null,
    built = null,
    reports,
    what,
    describe = false,
  }: {
    /** The dataset, without a branch. */
    ds: string;
    branch?: string | null;
    /** The commit it was made from. */
    built?: number | null;
    /** The community reports an answer cites, instead of `built`. */
    reports?: CitedReport[];
    what: 'answer' | 'report' | 'build';
    /** Say it in a sentence too, also when it cannot be checked. */
    describe?: boolean;
  } = $props();

  let head = $state.raw<GraphHead | null>(null);
  let failed = $state(false);
  /** `reports` as the reports graph has them now, or null when that is not known. */
  let current = $state.raw<CitedReport[] | null>(null);
  /** The id and head of the named branch when they last moved. The dataset list has main's only. */
  let moved = $state<string | null>(null);
  const runs = new LatestRun();

  const who = $derived(
    JSON.stringify([auth.who?.principal.kind, auth.who?.principal.name, auth.who?.principal.owner]),
  );
  const dataset = $derived(app.datasets.find((d) => d.name === ds));
  const id = $derived(dataset?.id);
  // reports are written and read on main only
  const named = $derived(!reports && branch && branch !== MAIN ? branch : null);
  const cited = $derived(reports ? JSON.stringify(reports.map((r) => r.iri)) : null);
  /** What the page has seen of the state to compare with. A change of it reads again. */
  const seen = $derived(JSON.stringify([id, named ? moved : dataset?.head]));

  async function load(target: string, principal: string, version: string, of?: CitedReport[]) {
    const owns = runs.claim('head');
    failed = false;
    if (of)
      void currentReports(ds, of, undefined, sharedReports(principal, version)).then(
        (now) => owns() && (current = now),
        () => owns() && (current = null),
      );
    try {
      const h = await sharedGraphHead(target, principal, version);
      if (owns()) head = h;
    } catch {
      if (owns()) failed = true;
    }
  }

  let last = '';
  $effect(() => {
    const target = onBranch(ds, named);
    const key = JSON.stringify([target, who, cited, id]);
    // a new head keeps the badge while it is read; another subject does not
    if (key !== last) {
      last = key;
      head = null;
      current = null;
    }
    if (built == null && !cited) return;
    void load(target, who, seen, cited ? untrack(() => reports) : undefined);
    return () => runs.abortAll();
  });

  // other clients write to a branch too, which leaves main and the dataset list as they were
  $effect(() => {
    if (!named || built == null) return;
    const [name, of, principal] = [ds, named, who];
    let stopped = false;
    let was: string | undefined;
    const poller = poll(
      async (retry) => {
        const list = await sharedRead(['branches', principal, name], () =>
          api.branches(name, undefined, retry),
        );
        const b = list.branches.find((x) => x.name === of);
        if (stopped || !b || (head?.head === b.head && (!was || was === b.id))) return false;
        was = b.id;
        moved = JSON.stringify([b.id, b.head]);
        return true;
      },
      { interval: 30_000, maxIdle: 300_000, immediate: false },
    );
    return () => {
      stopped = true;
      moved = null;
      poller.stop();
    };
  });

  const outdated = $derived(
    (current ?? []).filter((r) => reportFreshness(r, head) === 'stale').length,
  );
  const verdict = $derived(cited ? reportsFreshness(current ?? [], head) : freshness(built, head));
  const noun = $derived(
    what === 'answer' ? 'This answer' : what === 'report' ? 'This report' : 'The last run',
  );
  const reason = $derived(
    cited
      ? `${outdated === 1 ? 'A report' : `${fmtInt(outdated)} reports`} behind this answer ${outdated === 1 ? 'was' : 'were'} replaced, or the graph has changed since ${outdated === 1 ? 'it was' : 'they were'} written.`
      : `${noun} read commit ${built}, and the graph has changed since. It is at commit ${head?.head}.`,
  );
</script>

{#if verdict === 'stale'}
  <span class="badge warn" data-testid="stale-badge" title={reason}>Stale</span>
  {#if describe}<span class="why">{reason}</span>{:else}<span class="sr-only">{reason}</span>{/if}
{:else if describe && verdict === 'unknown' && (failed || head || built == null)}
  <span class="faint why"
    >Whether the graph has changed since {failed ? 'could not be checked' : 'is not known'}.</span
  >
{/if}

<style>
  .why {
    font-size: var(--fs-sm);
  }
</style>
