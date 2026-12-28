<script lang="ts">
  // Isolates a panel's render or reactivity failure so one bad response or component error
  // replaces only that panel with an inline Retry card instead of crashing the whole page.
  import type { Snippet } from 'svelte';
  import { errorMessage } from '$lib/api';
  import Icon from './Icon.svelte';

  let {
    title,
    children,
  }: {
    title: string;
    children: Snippet;
  } = $props();
</script>

<svelte:boundary>
  {@render children()}
  {#snippet failed(error, reset)}
    <section class="panel panel-boundary-error" aria-label={title}>
      <div class="panel-head">
        <h2>{title}</h2>
      </div>
      <div class="panel-body">
        <div class="error-box boundary-box" role="alert">
          <div class="boundary-row">
            <Icon name="alert" size={15} />
            <div class="boundary-copy">
              <strong>This panel could not be shown.</strong>
              <p class="muted small">{errorMessage(error)}</p>
            </div>
            <button type="button" class="btn sm" onclick={reset}>Retry</button>
          </div>
        </div>
      </div>
    </section>
  {/snippet}
</svelte:boundary>

<style>
  .boundary-box {
    display: grid;
    gap: var(--sp-2);
  }
  .boundary-row {
    display: flex;
    align-items: flex-start;
    gap: var(--sp-2);
    flex-wrap: wrap;
  }
  .boundary-row :global(.icon) {
    flex: none;
    margin-top: var(--sp-half);
    color: var(--danger);
  }
  .boundary-copy {
    flex: 1 1 200px;
    min-width: 0;
    display: grid;
    gap: var(--sp-1);
  }
  .small {
    font-size: var(--fs-sm);
    overflow-wrap: anywhere;
  }
</style>
