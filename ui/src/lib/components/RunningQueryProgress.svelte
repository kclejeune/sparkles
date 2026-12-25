<script lang="ts">
  import { fmtCount } from '$lib/format';
  import { memoryUsage, timeUsage, type RunningQuery, type Usage } from '$lib/running-queries';
  let { query }: { query: RunningQuery } = $props();
</script>

{#snippet figure(name: string, use: Usage | undefined)}
  {#if use}
    <span class="use">
      {#if use.ratio != null}
        <progress max="1" value={use.ratio} aria-label="{name} of the limit"></progress>
      {/if}
      <span title={name}>{use.text}</span>
    </span>
  {/if}
{/snippet}

<span class="running">
  {#if query.phase}<span class="badge">{query.phase}</span>{/if}
  {#if query.rowsEmitted != null}<span>{fmtCount(query.rowsEmitted, 'row')}</span>{/if}
  {@render figure('Memory', memoryUsage(query))}
  {@render figure('Time', timeUsage(query))}
</span>

<style>
  .running,
  .use {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }
  .use {
    gap: 4px;
    white-space: nowrap;
  }
  progress {
    width: 64px;
  }
</style>
