<script lang="ts">
  import { resolve } from '$app/paths';
  import { page } from '$app/state';
  import Icon from '$components/Icon.svelte';
  import NotFound from '$components/NotFound.svelte';
</script>

{#if page.status === 404}
  <NotFound />
{:else}
  <div class="page-container error-wrap">
    <section class="panel error-card" role="alert">
      <div class="error-head">
        <Icon name="alert" size={20} />
        <div>
          <h1>This page could not be shown</h1>
          <p class="muted">An unexpected error prevented this view from loading.</p>
        </div>
      </div>
      <div class="error-box">{page.error?.message ?? 'Unknown error'}</div>
      <div class="error-actions">
        <button type="button" class="btn primary" onclick={() => location.reload()}>Reload</button>
        <a class="btn" href={resolve('/datasets')}>Back to datasets</a>
      </div>
    </section>
  </div>
{/if}

<style>
  .error-wrap {
    justify-items: start;
  }
  .error-card {
    width: min(100%, 560px);
    padding: var(--sp-5);
    display: grid;
    gap: var(--sp-4);
  }
  .error-head {
    display: flex;
    align-items: flex-start;
    gap: var(--sp-3);
  }
  .error-head :global(.icon) {
    flex: none;
    margin-top: var(--sp-1);
    color: var(--danger);
  }
  .error-head p {
    margin-top: var(--sp-1);
  }
  .error-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--sp-2);
  }
</style>
