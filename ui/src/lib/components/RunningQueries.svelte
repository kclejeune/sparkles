<script lang="ts">
  // The caller's running queries, and those of everyone for a server administrator, on the
  // server page (spec U04 §2.4).
  import { onMount } from 'svelte';
  import { errorMessage, json } from '$lib/api';
  import { poll, type Poller } from '$lib/poll';
  import { cancelRunning } from '$lib/progress';
  import type { RunningQuery } from '$lib/running-queries';
  import RunningPlanDialog from './RunningPlanDialog.svelte';
  import RunningQueryProgress from './RunningQueryProgress.svelte';

  type Running = RunningQuery & { dataset: string };

  let queries = $state<Running[]>([]);
  let loaded = $state(false);
  let error = $state('');
  let stopping = $state<Record<string, boolean>>({});
  let watched = $state<Running | null>(null);
  let poller: Poller | undefined;

  onMount(() => {
    const reading = new AbortController();
    poller = poll(
      async (retry) => {
        try {
          const rows = await json<Running[]>('/api/v1/server/queries', {
            cache: 'no-store',
            signal: reading.signal,
            retry,
          });
          if (reading.signal.aborted) return;
          queries = rows;
          loaded = true;
          error = '';
        } catch (e) {
          if (!reading.signal.aborted) error = errorMessage(e);
        }
      },
      { interval: 5000 },
    );
    return () => {
      poller?.stop();
      reading.abort();
    };
  });

  async function stop(q: Running) {
    stopping[q.registration] = true;
    try {
      await cancelRunning(q.id, q.registration);
      await poller?.refresh();
    } catch (e) {
      error = errorMessage(e);
    } finally {
      delete stopping[q.registration];
    }
  }
</script>

<section class="panel" aria-label="Running queries">
  <div class="panel-head">
    <h2>Running queries</h2>
    <button class="btn sm ghost" onclick={() => void poller?.refresh()}>Refresh</button>
  </div>
  <div class="panel-body">
    {#if error}<p role="alert">{error}</p>{/if}
    {#each queries as q (q.registration)}
      <div class="query">
        <strong>{q.dataset}{q.branch && q.branch !== 'main' ? `@${q.branch}` : ''}</strong>
        <code>{q.id}</code>
        <span class="faint">{q.principal} · {q.state}</span>
        <RunningQueryProgress query={q} />
        <button class="btn sm" onclick={() => (watched = q)}>Live plan</button>
        <button
          class="btn sm"
          disabled={stopping[q.registration] || q.state === 'cancelling'}
          onclick={() => void stop(q)}>Stop</button
        >
      </div>
    {:else}
      {#if loaded}<p class="faint">No running queries.</p>{/if}
    {/each}
  </div>
</section>
{#if watched}<RunningPlanDialog
    id={watched.id}
    registration={watched.registration}
    onclose={() => (watched = null)}
  />{/if}

<style>
  .query {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    margin-block: 6px;
  }
  code {
    overflow-wrap: anywhere;
  }
</style>
