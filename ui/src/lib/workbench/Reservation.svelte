<script lang="ts">
  import { onDestroy } from 'svelte';
  import { errorMessage } from '$lib/api';
  import { discover, reserve } from './catalog';
  let {
    target,
    graph,
    label,
    refresh,
    ready = $bindable(false),
    reserved = $bindable(''),
  }: {
    target: string;
    graph: string | null;
    label: string;
    refresh: () => Promise<void>;
    ready: boolean;
    reserved: string;
  } = $props();
  let policies = $state<Awaited<ReturnType<typeof discover>>>([]);
  let chosen = $state(0);
  let pending = $state(false);
  let problem = $state('');
  const needsLabel = $derived(policies[chosen]?.policy.rule.kind === 'slug');
  const grantNote =
    'Reserving an IRI on main requires Query access to the entire dataset and Update access to the reservation graph.';
  let live = true;
  onDestroy(() => {
    live = false;
  });
  $effect(() => {
    const ctl = new AbortController();
    ready = false;
    reserved = '';
    problem = '';
    policies = [];
    chosen = 0;
    discover(target, graph, ctl.signal).then(
      (rows) => {
        if (ctl.signal.aborted) return;
        policies = rows;
        ready = rows.length === 0;
      },
      (e) => {
        if (!ctl.signal.aborted) problem = errorMessage(e) + ' ' + grantNote;
      },
    );
    return () => ctl.abort();
  });
  async function mint() {
    if (pending || ready || (!reserved && needsLabel && !label.trim())) return;
    pending = true;
    problem = '';
    try {
      if (!reserved) {
        const iri = await reserve(target, policies[chosen], label);
        if (!live) return;
        reserved = iri;
      }
      // A reservation advances main's commit. Re-read the editor's tag before preview.
      await refresh();
      if (live) ready = true;
    } catch (e) {
      if (live)
        problem = reserved
          ? 'The IRI is reserved. Refresh the graph before previewing. ' + errorMessage(e)
          : errorMessage(e) + ' ' + grantNote;
    } finally {
      if (live) pending = false;
    }
  }
</script>

{#if policies.length}
  <label class="f"
    >Vocabulary policy
    <select class="select" bind:value={chosen} disabled={pending || !!reserved}>
      {#each policies as row, i (row.resource)}
        <option value={i}>{row.resource} · {row.policy.rule.kind} · {row.policy.namespace}</option>
      {/each}
    </select>
  </label>
  <p class="muted">Reservations on main survive cancellation.</p>
  {#if reserved}<output class="mono">{reserved}</output>
    {#if !ready}<button type="button" class="btn" disabled={pending} onclick={mint}
        >{pending ? 'Refreshing…' : 'Retry graph refresh'}</button
      >{/if}
  {:else}<button
      type="button"
      class="btn"
      disabled={pending || (needsLabel && !label.trim())}
      onclick={mint}>{pending ? 'Reserving…' : 'Reserve IRI'}</button
    >{/if}
{:else if !ready && !problem}<p role="status">Reading vocabulary policies…</p>{/if}
{#if problem}<p class="error-box" role="alert">{problem}</p>{/if}
