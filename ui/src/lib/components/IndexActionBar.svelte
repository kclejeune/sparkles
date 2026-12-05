<script lang="ts">
  // Action bar for single-index panels (full-text and spatial): an index-specific leading
  // action followed by Disable, Configure… and Rebuild.
  import type { Snippet } from 'svelte';
  import Icon from './Icon.svelte';

  let {
    readOnly = false,
    busy = false,
    rebuildDisabled = false,
    ondisable,
    onconfigure,
    onrebuild,
    leading,
  }: {
    readOnly?: boolean;
    busy?: boolean;
    rebuildDisabled?: boolean;
    ondisable: () => void;
    onconfigure: () => void;
    onrebuild: () => void;
    leading?: Snippet;
  } = $props();
</script>

<div class="row actions">
  {@render leading?.()}
  <span class="spacer"></span>
  <button class="btn sm" onclick={ondisable} disabled={readOnly} title="Delete the index"
    ><Icon name="trash" size={13} /> Disable</button
  >
  <button class="btn sm" onclick={onconfigure} disabled={readOnly || busy}
    ><Icon name="filter" size={13} /> Configure…</button
  >
  <button
    class="btn sm"
    onclick={onrebuild}
    disabled={readOnly || busy || rebuildDisabled}
    title="Rebuild the index from the current data"
    ><Icon name="refresh" size={13} /> Rebuild</button
  >
</div>

<style>
  .actions {
    flex-wrap: wrap;
  }
</style>
