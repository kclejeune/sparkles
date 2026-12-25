<script lang="ts">
  // The live plan of a query that another page or client started (spec U04 §2.4). The
  // query's text is not shown, because the server does not keep it.
  import { onMount } from 'svelte';
  import { errorMessage } from '$lib/api';
  import {
    applyProgress,
    cancelRunning,
    followProgress,
    type FollowEnd,
    type LiveProgress,
  } from '$lib/progress';
  import LivePlan from './LivePlan.svelte';
  import Modal from './Modal.svelte';

  let { id, registration, onclose }: { id: string; registration: string; onclose: () => void } =
    $props();

  let open = $state(true);
  let progress = $state.raw<LiveProgress | null>(null);
  let end = $state<FollowEnd | null>(null);
  let stopping = $state(false);
  let failure = $state('');
  let selected = $state<string | null>(null);

  const WHY: Partial<Record<FollowEnd, string>> = {
    unwatched:
      'This query reports no operators. A client asks for them with the header Sparkles-Progress: true, as the query page does.',
    unavailable: 'The query has ended, or this server does not report live plans.',
    lost: 'Access to the dataset changed, so the live plan stopped.',
  };

  onMount(() => {
    const following = new AbortController();
    void followProgress(id, (e) => (progress = applyProgress(progress, e)), following.signal, {
      registration,
    }).then((how) => (end = how));
    return () => following.abort();
  });

  async function stop() {
    stopping = true;
    failure = '';
    try {
      await cancelRunning(id, registration);
    } catch (e) {
      stopping = false;
      failure = errorMessage(e);
    }
  }
</script>

<Modal bind:open title="Live plan" width={960} {onclose}>
  <p class="faint">Query <code>{id}</code></p>
  {#if failure}<p role="alert">{failure}</p>{/if}
  {#if end && WHY[end]}<p role="status">{WHY[end]}</p>{/if}
  {#if progress}
    <div class="plan-box">
      <LivePlan
        {progress}
        {stopping}
        {selected}
        onstop={() => void stop()}
        onselect={(node) => (selected = node)}
        onclear={() => (selected = null)}
      />
    </div>
  {:else if !end}
    <p role="status"><span class="spinner"></span> Waiting for the plan…</p>
  {/if}
</Modal>

<style>
  .plan-box {
    height: min(60vh, 520px);
    border: 1px solid var(--border);
    border-radius: var(--r);
    overflow: hidden;
  }
  code {
    overflow-wrap: anywhere;
  }
</style>
