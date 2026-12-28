<script lang="ts">
  // RDF behind a readable card, closed until someone asks for it. The body is not rendered
  // while it is closed, so a long list of cards stays light.
  import type { Snippet } from 'svelte';
  import { toasts } from '$lib/app.svelte';
  import Icon from './Icon.svelte';

  let {
    summary,
    rdf,
    children,
  }: {
    summary: string;
    /** Turtle or TriG, shown as it is and copied with one button. */
    rdf?: string;
    children?: Snippet;
  } = $props();
  let open = $state(false);

  async function copy() {
    if (!rdf) return;
    try {
      await navigator.clipboard.writeText(rdf);
      toasts.push('success', 'Copied RDF', undefined, 1600);
    } catch (e) {
      toasts.error('Could not copy', e);
    }
  }
</script>

<details class="disclosure" bind:open>
  <summary>{summary}</summary>
  {#if open}
    <div class="disclosure-body body">
      {@render children?.()}
      {#if rdf}
        <div class="code">
          <pre class="mono">{rdf}</pre>
          <button type="button" class="btn ghost sm icon" aria-label="Copy RDF" onclick={copy}
            ><Icon name="copy" size={13} /></button
          >
        </div>
      {/if}
    </div>
  {/if}
</details>

<style>
  .disclosure {
    min-width: 0;
  }
  .body {
    min-width: 0;
    gap: var(--sp-2);
  }
  .code {
    position: relative;
    min-width: 0;
    border: 1px solid var(--border);
    border-radius: var(--r);
    background: var(--surface-2);
  }
  pre {
    margin: 0;
    padding: var(--sp-2) var(--sp-8) var(--sp-2) var(--sp-3);
    overflow-x: auto;
    font-size: var(--fs-xs);
    white-space: pre;
  }
  .code .btn {
    position: absolute;
    top: var(--sp-1);
    right: var(--sp-1);
  }
</style>
