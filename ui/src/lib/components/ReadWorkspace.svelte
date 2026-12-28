<script lang="ts">
  import type { Snippet } from 'svelte';
  import { resolve } from '$app/paths';
  import { auth } from '$lib/auth.svelte';
  import { branchAccess } from '$lib/workbench/access.svelte';
  import Icon from './Icon.svelte';

  let {
    children,
    name,
    branch,
  }: {
    children: Snippet;
    name: string | null;
    branch: string | null;
  } = $props();
  const access = branchAccess(
    () => name ?? '',
    () => (auth.serverAdmin ? null : branch),
  );
</script>

<!-- A workspace owns its results, including hidden tabs and graph caches. Retiring the
     whole view also stops its streams and pollers while the reader backs off. -->
{#if auth.error}
  <div class="page-container workspace-state-wrap">
    <section class="panel workspace-state" role="alert">
      <div class="state-head">
        <Icon name="alert" size={18} />
        <div>
          <h2>The server is not responding</h2>
          <p class="muted">Could not check access right now. Check the connection and try again.</p>
        </div>
      </div>
      <details class="disclosure">
        <summary>Technical details</summary>
        <div class="disclosure-body">
          <p class="mono detail">{auth.error}</p>
        </div>
      </details>
      <div class="state-actions">
        <button class="btn primary" disabled={auth.rechecking} onclick={() => auth.load()}
          >Retry</button
        >
        <a class="btn" href={resolve('/datasets')}>Back to datasets</a>
      </div>
    </section>
  </div>
{:else if !auth.reader || !access.confirmed}
  <div class="page-container workspace-state-wrap">
    <section class="panel workspace-state neutral" role="status">
      <div class="state-head">
        <span class="spinner" aria-hidden="true"></span>
        <div>
          <h2>Checking access</h2>
          <p class="muted">Waiting to check access…</p>
        </div>
      </div>
    </section>
  </div>
{:else if !access.known}
  <div class="page-container workspace-state-wrap">
    <section class="panel workspace-state" role="alert">
      <div class="state-head">
        <Icon name="alert" size={18} />
        <div>
          <h2>Could not check branch access</h2>
          <p class="muted">The server did not confirm access to this branch.</p>
        </div>
      </div>
      <div class="state-actions">
        <button class="btn primary" onclick={() => access.retry()}>Retry</button>
        <a class="btn" href={resolve('/datasets')}>Back to datasets</a>
      </div>
    </section>
  </div>
{:else if name && !access.can('read')}
  <div class="page-container workspace-state-wrap">
    <section class="panel workspace-state" role="alert">
      <div class="state-head">
        <Icon name="lock" size={18} />
        <div>
          <h2>No read access to this dataset</h2>
          <p class="muted">Choose another dataset or ask an administrator for read access.</p>
        </div>
      </div>
      <div class="state-actions">
        <a class="btn primary" href={resolve('/datasets')}>Choose another dataset</a>
      </div>
    </section>
  </div>
{:else}
  {#key auth.who}
    {@render children()}
  {/key}
{/if}

<style>
  .workspace-state-wrap {
    justify-items: start;
  }
  .workspace-state {
    width: min(100%, 540px);
    padding: var(--sp-5);
    display: grid;
    gap: var(--sp-4);
    border-color: color-mix(in srgb, var(--danger) 35%, var(--border));
  }
  .workspace-state.neutral {
    border-color: var(--border);
  }
  .state-head {
    display: flex;
    align-items: flex-start;
    gap: var(--sp-3);
  }
  .state-head :global(.icon) {
    flex: none;
    margin-top: var(--sp-half);
    color: var(--danger);
  }
  .state-head h2 {
    font-size: var(--fs-md);
    margin-bottom: var(--sp-1);
  }
  .detail {
    font-size: var(--fs-sm);
    color: var(--text-2);
    overflow-wrap: anywhere;
  }
  .state-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
</style>
