<script lang="ts">
  import { onMount, onDestroy } from 'svelte';
  import { request, json, errorMessage } from '$lib/api';
  import LiveQuery from './LiveQuery.svelte';
  import { fmtBytes } from '$lib/format';
  let { name, canEdit, head }: { name: string; canEdit: boolean; head?: number } = $props();
  type View = {
    name: string;
    state: string;
    definition: { query?: string; storedQuery?: string };
    commit?: number;
    rows?: number;
    stateBytes?: number;
  };
  const root = $derived('/$/views/' + encodeURIComponent(name));
  let views = $state<View[]>([]),
    detail = $state<View>(),
    message = $state(''),
    busy = $state(false);
  let title = $state(''),
    query = $state('SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 100');
  let watching = $state(false);
  const ctl = new AbortController();
  async function run(action?: () => Promise<void>) {
    busy = true;
    message = '';
    try {
      if (action) await action();
      views = (await json<{ views: View[] }>(root, { signal: ctl.signal, cache: 'no-store' }))
        .views;
    } catch (e) {
      message = errorMessage(e);
    } finally {
      busy = false;
    }
  }
  onMount(() => {
    void run();
  });
  onDestroy(() => {
    ctl.abort();
  });
</script>

<div class="row">
  <h3>Views on main</h3>
  <button class="btn sm" disabled={busy} onclick={() => run()}>Refresh views</button>
</div>
{#if message}<p role="alert">{message}</p>{/if}
{#each views as v (v.name)}
  <div class="row">
    <button
      class="btn ghost sm"
      disabled={busy}
      onclick={() =>
        run(async () => {
          detail = await json<View>(root + '/' + encodeURIComponent(v.name), {
            signal: ctl.signal,
            cache: 'no-store',
          });
          watching = false;
          title = v.name;
          query = detail.definition.query ?? '';
        })}>{v.name}</button
    >
    <span class="badge">{v.state}</span>{v.rows ?? '—'} rows · commit {v.commit ?? '—'}
    {#if head != null && v.commit != null && head >= v.commit}
      · {head - v.commit} commits behind{/if}
    {#if v.stateBytes != null}
      · {fmtBytes(v.stateBytes)}{/if}
    {#if canEdit}<button
        class="btn sm danger"
        disabled={busy}
        onclick={() => {
          if (confirm('Delete view ' + v.name + '?'))
            void run(async () => {
              await request(root + '/' + encodeURIComponent(v.name), { method: 'DELETE' });
              if (detail?.name === v.name) {
                detail = undefined;
                watching = false;
                title = '';
              }
            });
        }}>Delete</button
      >{/if}
  </div>
{:else}{#if !busy}<p class="faint">No views.</p>{/if}{/each}
{#if detail}<details open>
    <summary>{detail.name} definition and status</summary>
    <pre>{JSON.stringify(detail, null, 2)}</pre>
  </details>{/if}
<label
  >Live query on main<textarea class="input mono" rows="5" bind:value={query} disabled={watching}
  ></textarea></label
>
<div class="row">
  {#if watching}<button class="btn sm" onclick={() => (watching = false)}>Stop live results</button>
  {:else}<button class="btn sm" disabled={!query.trim()} onclick={() => (watching = true)}
      >Start live results</button
    >{/if}
  {#if canEdit}
    <input class="input" placeholder="View name" aria-label="View name" bind:value={title} />
    <button
      class="btn sm"
      disabled={busy ||
        !title.trim() ||
        !query.trim() ||
        views.some((v) => v.name === title.trim())}
      onclick={() =>
        run(async () => {
          detail = await json<View>(root + '/' + encodeURIComponent(title.trim()), {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ query }),
          });
        })}>Create view</button
    >
  {/if}
</div>
{#if watching}<LiveQuery {name} {query} />{/if}

<style>
  textarea {
    width: 100%;
    display: block;
    margin: 6px 0;
  }
  pre {
    max-height: 20rem;
    overflow: auto;
  }
  .row {
    flex-wrap: wrap;
    margin-block: 8px;
  }
</style>
