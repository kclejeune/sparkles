<script lang="ts">
  // What a write does to the results of the target's validation guard, one section for each
  // language of a combined guard.
  import { languageName, type ShapeDelta } from '$lib/consequences';
  import { fmtInt } from '$lib/format';
  import type { PrefixMap } from '$lib/rdf';
  import GuardReportView from './GuardReportView.svelte';

  let { deltas, prefixes }: { deltas: ShapeDelta[]; prefixes: PrefixMap } = $props();

  const count = (n: number | null) => (n === null ? 'Unknown' : fmtInt(n));
  const VERDICTS: Record<string, string> = {
    passed: 'The guard accepts this write.',
    warned: 'The guard accepts this write with warnings.',
    rejected: 'The guard refuses this write.',
    skipped: 'No shape reads what this write changes.',
    bypassed: 'Validation was bypassed.',
  };
</script>

{#each deltas as d, i (i)}
  <section aria-label="{languageName(d.report)} results">
    <h3>
      {languageName(d.report)}
      {#if d.conforms === null}<span class="badge warn">Conformance unknown</span>
      {:else if d.conforms}<span class="badge ok">No blocking results after the write</span>
      {:else}<span class="badge danger">{count(d.after)} blocking after the write</span>{/if}
    </h3>
    {#if d.report.status && VERDICTS[d.report.status]}<p>{VERDICTS[d.report.status]}</p>{/if}
    <dl>
      <div>
        <dt>New violations</dt>
        <dd>{count(d.introduced)}</dd>
      </div>
      <div>
        <dt>Resolved violations</dt>
        <dd>{count(d.resolved)}</dd>
      </div>
      <div>
        <dt>Blocking before</dt>
        <dd>{count(d.before)}</dd>
      </div>
      <div>
        <dt>Blocking after</dt>
        <dd>{count(d.after)}</dd>
      </div>
    </dl>
    {#if d.report.results?.length}<GuardReportView report={d.report} {prefixes} />{/if}
  </section>
{/each}

<style>
  section {
    display: grid;
    gap: var(--sp-2);
  }
  h3 {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
  p {
    margin: 0;
  }
  dl {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 24px;
    margin: 0;
  }
  dt {
    color: var(--text-2);
    font-size: var(--fs-xs);
  }
  dd {
    margin: 2px 0 0;
    font-variant-numeric: tabular-nums;
  }
</style>
