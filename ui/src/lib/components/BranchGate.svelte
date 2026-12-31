<script lang="ts">
  import { confirmWrite } from '$lib/instances.svelte';
  import { onMount, onDestroy } from 'svelte';
  import { json, errorMessage } from '$lib/api';
  let {
    name,
    branch,
    canEdit = false,
  }: { name: string; branch: string; canEdit?: boolean } = $props();
  const root = $derived(
    '/api/v1/datasets/' +
      encodeURIComponent(name) +
      '/branches/' +
      encodeURIComponent(branch) +
      '/gate',
  );
  type Suite = { suite: string; revision: string; state: string };
  type Run = { suite: string; stale: boolean; passed: boolean; overridden?: { reason: string } };
  let suites = $state<Suite[]>([]),
    runs = $state<Run[]>([]),
    next = $state<number | null>(),
    text = $state(''),
    error = $state(''),
    busy = $state(false),
    loaded = $state(false);
  const ctl = new AbortController();
  async function load(action: 'load' | 'more' | 'save') {
    busy = true;
    error = '';
    try {
      const opts = { signal: ctl.signal, cache: 'no-store' as const };
      if (action !== 'more') {
        const save =
          action === 'save'
            ? {
                method: 'PUT',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ suites: text.split(/\s+/).filter(Boolean) }),
              }
            : {};
        suites = (await json<{ suites: Suite[] }>(root, { ...opts, ...save })).suites;
        text = suites.map((s) => s.suite).join('\n');
        loaded = true;
      }
      const page = await json<{ runs: Run[]; next: number | null }>(
        root + '/runs?limit=20' + (action === 'more' ? '&after=' + encodeURIComponent(next!) : ''),
        opts,
      );
      runs = action === 'more' ? [...runs, ...page.runs] : page.runs;
      next = page.next;
    } catch (e) {
      error = errorMessage(e);
    } finally {
      busy = false;
    }
  }
  onMount(() => {
    void load('load');
  });
  onDestroy(() => ctl.abort());
</script>

<div class="gate">
  <strong>Required suites for {branch}</strong>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if loaded}
    {#each suites as s}<p>{s.suite} · {s.state} · <code>{s.revision}</code></p>{:else}<p>
        None required.
      </p>{/each}
    {#if canEdit}
      <label
        >Suite IRIs, one per line<textarea class="input mono" rows="3" bind:value={text}
        ></textarea></label
      >
      <button
        class="btn sm"
        disabled={busy}
        onclick={() => {
          if (
            confirmWrite(
              text.trim()
                ? 'Pin these suites at the current head?'
                : 'Remove all gate requirements?',
            )
          )
            void load('save');
        }}>Save requirements</button
      >
    {/if}
    <h4>Gate runs</h4>
    {#each runs as r}
      <details>
        <summary
          >{r.suite} · {r.overridden ? 'overridden' : r.passed ? 'passed' : 'failed'}
          {r.stale ? '· stale' : ''}</summary
        >
        <pre>{JSON.stringify(r, null, 2)}</pre>
      </details>
    {:else}<p>No recorded runs.</p>{/each}
    {#if next != null}<button class="btn sm" disabled={busy} onclick={() => load('more')}
        >More runs</button
      >{/if}
  {/if}
  <button class="btn sm ghost" disabled={busy} onclick={() => load('load')}>Refresh gate</button>
</div>

<style>
  .gate {
    white-space: normal;
    overflow-wrap: anywhere;
    padding-block: 8px;
  }
  textarea {
    display: block;
    width: 100%;
  }
  pre {
    white-space: pre-wrap;
    max-height: 16rem;
    overflow: auto;
  }
</style>
