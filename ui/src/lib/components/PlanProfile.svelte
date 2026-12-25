<script lang="ts">
  // The strip under a plan tree: the state of the plan's numbers, and the estimates and
  // measurements of the operator that is selected, hovered or focused, side by side. The
  // live region speaks selections only, since hovering moves too fast to announce.
  import type { PlanTrace } from '$lib/plan-pattern-trace.svelte';
  import { measuresOf, NO_MEASURES, spokenProfile } from '$lib/plan-pattern-profile';
  import { fmtBytes } from '$lib/format';

  let {
    trace,
    executed,
    shown = null,
    selected = null,
    peakBytes = undefined,
  }: {
    trace: PlanTrace;
    executed: boolean;
    /** the operator whose numbers show */
    shown?: string | null;
    /** the operator selected, which is announced */
    selected?: string | null;
    /** the peak memory of the whole query, when the server sent it */
    peakBytes?: number;
  } = $props();

  const status = $derived(trace.status);
  const op = $derived(trace.op(shown));
  const measures = $derived(op ? measuresOf(op, executed) : NO_MEASURES);
  const matched = $derived(op ? trace.matched(op.id) : null);
  const unmatched = $derived(op ? trace.unmatched(op.id) : 0);
  const note = $derived.by(() => {
    if (status.stale)
      return "The editor's text differs from the query of this plan, so the editor is not highlighted.";
    if (trace.problem) return trace.problem;
    if (!op) return `${status.detail} Select an operator to highlight its patterns.`;
    if (unmatched)
      return `${unmatched} of its patterns ${unmatched === 1 ? 'is' : 'are'} not highlighted.`;
    if (matched === 0) return 'No pattern of the query matches this operator.';
    return status.state === 'measured' ? '' : status.detail;
  });
  const said = $derived.by(() => {
    const s = trace.op(selected);
    return s ? spokenProfile(s, executed, trace.stale ? null : trace.matched(s.id)) : '';
  });
  const BADGE = { measured: 'ok', partial: 'warn', estimate: 'info', unavailable: '' } as const;
</script>

<section
  class="profile"
  aria-label="Operator profile"
  data-state={status.state}
  data-stale={status.stale}
>
  <div class="state">
    <span class="badge {BADGE[status.state]}" title={status.detail}>{status.label}</span>
    {#if status.stale}<span class="badge warn">Stale</span>{/if}
    {#if op}
      <strong>{op.node.operator}</strong>
      <span class="faint mono">{op.id}</span>
    {/if}
    <span class="faint note" title={note}>{note}</span>
  </div>
  <!-- the table stays when no operator is chosen: a strip that grew under the pointer would
       move the rows of the tree away from it -->
  <div class="scroll-x">
    <table>
      <thead>
        <tr>
          <td></td>
          {#each measures as m (m.name)}<th scope="col">{m.name}</th>{/each}
          {#if peakBytes != null}<th scope="col">Whole query, peak</th>{/if}
        </tr>
      </thead>
      <tbody>
        <tr>
          <th scope="row">Estimated</th>
          {#each measures as m (m.name)}
            <td class:faint={m.estimated == null}>{m.estimated ?? m.unestimated}</td>
          {/each}
          {#if peakBytes != null}<td class="faint">not estimated</td>{/if}
        </tr>
        <tr>
          <th scope="row">Measured</th>
          {#each measures as m (m.name)}
            <td class:faint={m.measured == null} class:mis={!!m.ratio}
              >{m.measured ?? m.missing}{m.partial ? ' (partial)' : ''}{m.ratio
                ? ` ⚠ ${m.ratio}`
                : ''}</td
            >
          {/each}
          {#if peakBytes != null}<td>{fmtBytes(peakBytes)}</td>{/if}
        </tr>
      </tbody>
    </table>
  </div>
  <p class="sr-only" aria-live="polite" data-testid="plan-live">{said}</p>
</section>

<style>
  .profile {
    flex: none;
    position: relative;
    padding: 6px 12px;
    border-top: 1px solid var(--border);
    background: var(--surface-2);
    font-size: var(--fs-sm);
  }
  .state {
    display: flex;
    align-items: center;
    gap: 8px;
    white-space: nowrap;
  }
  .state > :not(.note) {
    flex: none;
  }
  .note {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .scroll-x {
    overflow-x: auto;
  }
  table {
    margin-top: 4px;
    border-collapse: collapse;
    font-variant-numeric: tabular-nums;
  }
  th {
    font-weight: 500;
    color: var(--text-2);
    text-align: left;
  }
  th,
  td {
    padding: 1px 16px 1px 0;
    white-space: nowrap;
  }
  td.mis {
    color: var(--danger);
    font-weight: 600;
  }
</style>
