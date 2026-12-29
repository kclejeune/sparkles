<script lang="ts">
  // Why a hit was retrieved: its text rank, its vector rank, the graph scope and the fused
  // rank. A signal the search did not use, or the server did not report, says so.
  import type { Signal } from '$lib/retrieval';

  let {
    signals,
    subject,
    expanded = false,
  }: {
    signals: Signal[];
    /** What was retrieved, for the disclosure's name. */
    subject: string;
    /** Show the breakdown at once, without the disclosure. */
    expanded?: boolean;
  } = $props();

  const short = (s: Signal) =>
    s.key === 'text' ? 'Text' : s.key === 'vector' ? 'Vector' : s.key === 'fused' ? 'Fused' : '';
  // the chips name the signals that ran; the breakdown names all of them
  const chips = $derived(signals.filter((s) => short(s) && s.state !== 'unused'));
  const scoped = $derived(signals.some((s) => s.key === 'scope' && s.state === 'used'));
</script>

{#snippet breakdown()}
  <dl class="signals">
    {#each signals as s (s.label)}
      <div data-signal={s.key} data-state={s.state}>
        <dt>{s.label}</dt>
        <dd>
          <span class="value">{s.value}</span>
          {#if s.note}<span class="faint">{s.note}</span>{/if}
        </dd>
      </div>
    {/each}
  </dl>
{/snippet}

{#if expanded}
  {@render breakdown()}
{:else}
  <details class="attribution">
    <summary aria-label="Why {subject} was retrieved">
      {#each chips as s (s.label)}
        <span class="chip" class:off={s.state !== 'used'}>{short(s)} {s.value}</span>
      {/each}
      {#if scoped}<span class="chip">Graph filter</span>{/if}
    </summary>
    {@render breakdown()}
  </details>
{/if}

<style>
  .attribution {
    margin-top: 2px;
    font-size: var(--fs-xs);
    white-space: normal;
  }
  summary {
    cursor: pointer;
    border-radius: var(--r-sm);
  }
  summary:focus-visible {
    outline: 2px solid var(--focus-ring);
  }
  .chip {
    white-space: nowrap;
    display: inline-block;
    margin-right: 4px;
    padding: 0 6px;
    border-radius: var(--r-pill);
    background: var(--surface-3);
    color: var(--text-2);
  }
  .chip.off {
    background: none;
    border: 1px dashed var(--border-strong);
  }
  .signals {
    display: grid;
    gap: 4px;
    margin: 4px 0;
    font-size: var(--fs-sm);
  }
  .signals > div {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--sp-2);
  }
  dt {
    flex: 0 0 9.5rem;
    color: var(--text-2);
  }
  /* moves below its label where the hit's column is narrow */
  dd {
    flex: 1 1 14rem;
    min-width: 0;
    margin: 0;
    overflow-wrap: anywhere;
  }
  .value {
    font-weight: 600;
  }
  [data-state='unused'] .value,
  [data-state='unknown'] .value,
  [data-state='absent'] .value {
    font-weight: 400;
    color: var(--text-2);
  }
</style>
