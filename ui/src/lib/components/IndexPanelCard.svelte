<script lang="ts">
  // Shared card shell for dataset index panels (full-text, spatial, vector): header,
  // loading/error/unsupported chrome, and bindable panel element for each panel's poller.
  import type { Snippet } from 'svelte';

  let {
    panel = $bindable<HTMLElement | undefined>(),
    title,
    headingId,
    loaded,
    error = null,
    errorTitle,
    unsupported = false,
    gap = 'md',
    headMeta,
    headEnd,
    unsupportedBody,
    children,
  }: {
    panel?: HTMLElement;
    title: string;
    headingId?: string;
    loaded: boolean;
    error?: string | null;
    errorTitle: string;
    unsupported?: boolean;
    gap?: 'md' | 'lg';
    headMeta?: Snippet;
    headEnd?: Snippet;
    unsupportedBody?: Snippet;
    children: Snippet;
  } = $props();
</script>

<section class="panel" aria-labelledby={headingId} bind:this={panel}>
  <div class="panel-head">
    <h2 id={headingId}>{title}</h2>
    {@render headMeta?.()}
    <span class="spacer"></span>
    {@render headEnd?.()}
  </div>
  <div class="panel-body index-body" class:wide={gap === 'lg'}>
    {#if error && !loaded}
      <div class="error-box">
        <strong>{errorTitle}</strong>
        <span class="muted">{error}</span>
      </div>
    {:else if !loaded}
      <div class="row faint"><span class="spinner"></span> Loading…</div>
    {:else if unsupported}
      {@render unsupportedBody?.()}
    {:else}
      {@render children()}
    {/if}
  </div>
</section>

<style>
  .index-body {
    display: grid;
    gap: 10px;
    font-size: var(--fs-sm);
    min-width: 0;
  }
  .index-body.wide {
    gap: 12px;
  }
  .index-body > :global(p) {
    margin: 0;
  }
</style>
