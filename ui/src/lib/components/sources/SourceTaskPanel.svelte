<script lang="ts">
  // The source tasks that `filter` accepts, from the one poller of `/$/tasks`.
  import { onMount } from 'svelte';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { retryOf } from '$lib/source-tasks.svelte';
  import { isSourceTask } from '$lib/sources';
  import type { SourceTask } from '$lib/sources-api';
  import { taskFeed } from '$lib/tasks.svelte';
  import SourceTaskCard from './SourceTaskCard.svelte';

  let {
    filter = () => true,
    limit = 5,
    quiet = false,
  }: {
    filter?: (t: SourceTask) => boolean;
    limit?: number;
    /** Draw nothing while there are no tasks. */
    quiet?: boolean;
  } = $props();

  const shown = $derived(taskFeed.tasks.filter(isSourceTask).filter(filter).slice(0, limit));
  onMount(() => taskFeed.subscribe(() => {}));
</script>

{#if shown.length || !quiet}
  <section class="panel" aria-labelledby="source-tasks-title">
    <div class="panel-head">
      <h2 id="source-tasks-title">Tasks</h2>
      {#if shown.length}<span class="count-badge">{shown.length}</span>{/if}
    </div>
    {#if taskFeed.error}
      <div class="panel-body">
        <div class="error-box" role="alert">Could not read the tasks. {taskFeed.error}</div>
      </div>
    {/if}
    {#each shown as t (`${t.id} ${t.startedAt}`)}
      <SourceTaskCard task={t} manage={sourceCatalog.manages} retry={retryOf(t)} />
    {:else}
      <p class="panel-body faint">
        {taskFeed.loaded
          ? 'No source tasks since the server started. Loads, fetches, checks and promotions show here.'
          : 'Loading tasks…'}
      </p>
    {/each}
  </section>
{/if}

<style>
  p {
    margin: 0;
  }
  .panel :global(.task + .task) {
    border-top: 1px solid var(--border);
  }
</style>
