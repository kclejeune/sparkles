<script lang="ts">
  // Banner list of declared entries removed in the runtime layer, each offering a button
  // to restore the server's configuration.
  import type { RemovedEntry } from '$lib/server-settings';
  import Icon from './Icon.svelte';

  let {
    items,
    entityLabel,
    entityNoun,
    sourceLabel,
    busy = false,
    onrestore,
  }: {
    items: readonly RemovedEntry[];
    entityLabel: string;
    entityNoun: string;
    sourceLabel: string;
    busy?: boolean;
    onrestore: (path: string, name: string) => void;
  } = $props();
</script>

{#if items.length}
  <div class="removed">
    {#each items as r (r.path)}
      <div class="removed-row" data-removed={r.name}>
        <Icon name="alert" size={13} />
        <span
          >{entityLabel} <span class="mono">{r.name}</span> from {sourceLabel} is removed here.</span
        >
        <span class="spacer"></span>
        <button
          class="btn sm"
          disabled={busy}
          onclick={() => onrestore(r.path, r.name)}
          aria-label="Use server config for {entityNoun} {r.name}">Use server config</button
        >
      </div>
    {/each}
  </div>
{/if}

<style>
  .removed {
    display: grid;
    gap: 6px;
    margin-top: 10px;
  }
  .removed-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 8px;
    padding: 6px 10px;
    border-radius: var(--r);
    border: 1px solid color-mix(in srgb, var(--warn) 40%, transparent);
    font-size: var(--fs-sm);
  }
  .removed-row :global(svg) {
    color: var(--warn);
  }
</style>
