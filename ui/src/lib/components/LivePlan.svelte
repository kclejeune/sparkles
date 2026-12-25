<script lang="ts">
  // The plan of a query while it runs (spec U04 §2.1): the tree with the counts so far, the
  // figures of the whole query, and the controls that stop it.
  import type { ComponentProps } from 'svelte';
  import { fmtBytes, fmtCount, fmtMs } from '$lib/format';
  import { livePlan, spokenProgress, type LiveProgress } from '$lib/progress';
  import PlanView from './PlanView.svelte';

  let {
    progress,
    plan = undefined,
    elapsedMs = undefined,
    stopping = false,
    onstop,
    onexplain,
    ...tree
  }: Omit<ComponentProps<typeof PlanView>, 'plan' | 'live' | 'executed'> & {
    progress: LiveProgress;
    /** `livePlan(progress)`, when the page has made it already. */
    plan?: ReturnType<typeof livePlan>;
    /** A clock that runs between two events. */
    elapsedMs?: number;
    /** Cancellation was asked for. */
    stopping?: boolean;
    onstop?: () => void;
    /** Stop the query and explain its plan. */
    onexplain?: () => void;
  } = $props();

  const shown = $derived(plan === undefined ? livePlan(progress) : plan);
  const OUTCOMES = {
    ok: 'Ended',
    cancelled: 'Cancelled',
    timeout: 'Timed out',
    budget: 'Over a limit',
    error: 'Failed',
  } as const;
  const state = $derived(
    progress.outcome ? OUTCOMES[progress.outcome] : stopping ? 'Stopping' : 'Running',
  );
  const elapsed = $derived(progress.outcome ? progress.elapsedMs : elapsedMs);
</script>

<section class="live" aria-label="Live plan">
  <div class="head">
    <strong>{state}</strong>
    <span class="figures" data-testid="live-figures">
      {fmtMs(elapsed ?? progress.elapsedMs)} · {fmtCount(progress.rowsSent, 'row')} sent
      {#if progress.operatorMemoryBytes != null}· {fmtBytes(progress.operatorMemoryBytes)} memory{/if}
      {#if progress.spilledBytes}· {fmtBytes(progress.spilledBytes)} spilled{/if}
    </span>
    <span class="spacer"></span>
    {#if !progress.outcome}
      {#if onstop}<button class="btn sm" disabled={stopping} onclick={onstop}>Stop</button>{/if}
      {#if onexplain}<button class="btn sm" disabled={stopping} onclick={onexplain}
          >Stop and explain</button
        >{/if}
    {/if}
  </div>
  <div class="body">
    {#if shown}
      <PlanView {...tree} plan={shown} live={progress.outcome ? null : progress} />
    {:else}
      <!-- the tree says why it cannot show the plan -->
      <PlanView plan={progress.plan} />
    {/if}
  </div>
  <p class="sr-only" aria-live="polite">{spokenProgress(progress)}</p>
</section>

<style>
  .live {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }
  .head {
    display: flex;
    flex: none;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 12px;
    padding: 6px 12px;
    border-bottom: 1px solid var(--border);
    font-size: var(--fs-sm);
  }
  .figures {
    color: var(--text-2);
    font-variant-numeric: tabular-nums;
  }
  .spacer {
    flex: 1;
  }
  .body {
    flex: 1;
    min-height: 0;
  }
</style>
