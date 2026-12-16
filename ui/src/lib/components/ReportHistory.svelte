<script lang="ts">
  import { type ValidationRun, downloadValidation } from '$lib/validation-queue';
  let {
    runs,
    selected = $bindable(),
    matches,
  }: { runs: ValidationRun[]; selected: number; matches: boolean } = $props();
  const run = $derived(runs[selected]);
</script>

{#if run}
  <div class="history">
    <label
      >Report history
      <select class="select sm" bind:value={selected}>
        {#each runs as entry, i (entry)}
          <option value={i}
            >{new Date(entry.started).toLocaleTimeString()} · {entry.options.graph} · {entry.report
              .results.length} results</option
          >
        {/each}
      </select>
    </label>
    <button
      class="btn sm"
      onclick={() =>
        downloadValidation(
          new Blob([JSON.stringify(run, null, 2)], { type: 'application/json' }),
          run.target,
          'saved-report.json',
        )}>Download saved report (.json)</button
    >
  </div>
  <p class="small">
    Checked {run.target} · {run.options.graph} · {run.options.syntax ?? 'ShEx'} · {run.options
      .reasoning == null
      ? 'server inference default'
      : run.options.reasoning
        ? 'with inferences'
        : 'asserted only'}{run.options.onlyNonconformant ? ' · nonconformant only' : ''}
  </p>
  {#if !matches}<p role="status">
      This report used different inputs. Validate again to check the current draft.
    </p>{/if}
  <details>
    <summary>Submitted shapes{run.map !== undefined ? ' and shape map' : ''}</summary>
    <pre>{run.shapes}</pre>
    {#if run.map !== undefined}<pre>{run.map}</pre>{/if}
  </details>
{/if}

<style>
  .history {
    display: flex;
    gap: 8px;
    align-items: center;
    flex-wrap: wrap;
  }
  label,
  select {
    max-width: 100%;
  }
  pre {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    max-height: 14rem;
    overflow: auto;
  }
  p {
    overflow-wrap: anywhere;
  }
</style>
