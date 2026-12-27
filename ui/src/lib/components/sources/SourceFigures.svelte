<script lang="ts">
  // Logical and stored bytes of a set of bindings. Each figure comes from records the caller
  // sees, so none of them hints at a hidden source.
  import { fmtBytes, fmtInt } from '$lib/format';
  import { share, type StorageFigures } from '$lib/sources';

  let { figures, label = 'Storage' }: { figures: StorageFigures; label?: string } = $props();
  const saved = $derived(share(figures.saved, figures.stored + figures.saved));
</script>

<dl class="figures" aria-label={label}>
  <div>
    <dt>Loaded graphs</dt>
    <dd>{fmtInt(figures.bindings)}</dd>
  </div>
  <div title="The raw size of each file, counted once for every graph that was loaded from it">
    <dt>Logical bytes</dt>
    <dd>{fmtBytes(figures.logical)}</dd>
  </div>
  <div title="The compressed chunks of each distinct file, counted in full">
    <dt>Stored bytes</dt>
    <dd>{fmtBytes(figures.stored)}</dd>
  </div>
  <div title="Logical bytes less stored bytes, over the files whose sizes are both known">
    <dt>Saved by sharing and compression</dt>
    <dd>
      {fmtBytes(figures.saved)}
      {#if saved && figures.saved}<span class="badge ok">{saved}</span>{/if}
    </dd>
  </div>
</dl>
{#if figures.unsized}
  <p class="faint">
    The logical bytes leave out {fmtInt(figures.unsized)}
    {figures.unsized === 1 ? 'graph' : 'graphs'} whose file size is unknown.
  </p>
{/if}

<style>
  p {
    margin: 0;
    font-size: var(--fs-sm);
  }
</style>
