<script lang="ts">
  // The totals of the server's source store. Reading them walks every chunk file and delays
  // installations meanwhile, so the panel reads once and then only on request.
  import { onMount } from 'svelte';
  import { fmtBytes, fmtCount, fmtInt } from '$lib/format';
  import { DatasetRead } from '$lib/read-state.svelte';
  import { share } from '$lib/sources';
  import { sourceStorage } from '$lib/sources-api';
  import ReadNotice from '$components/ReadNotice.svelte';

  const read = new DatasetRead(
    (_key, signal, retry) => sourceStorage({ signal, retry }),
    Number.POSITIVE_INFINITY,
  );
  const load = () => void read.load('store');
  onMount(() => {
    load();
    return () => read.stop();
  });
  const s = $derived(read.data);
  const phase = $derived(read.phase(0));
  const used = $derived(s ? share(s.store.storedBytes, s.storeLimitBytes) : null);
  const saved = $derived(
    s ? share(s.store.savedBytes, s.store.chunkBytes + s.store.savedBytes) : null,
  );
</script>

<section class="panel" id="source-store" aria-labelledby="source-store-title">
  <div class="panel-head">
    <h2 id="source-store-title">Source store</h2>
    <span class="muted">All datasets</span>
    <span class="spacer"></span>
    <button class="btn sm" disabled={read.loading} onclick={load}>Read again</button>
  </div>
  <div class="panel-body body">
    <ReadNotice
      {phase}
      what="the source store"
      error={read.error}
      at={read.at}
      busy={read.loading}
      unsupported="This server does not report its source store."
      onretry={load}
    />
    {#if s}
      <dl class="figures">
        <div>
          <dt>Stored</dt>
          <dd>
            {fmtBytes(s.store.storedBytes)}
            {#if used}<span class="badge">{used} of {fmtBytes(s.storeLimitBytes)}</span>{/if}
          </dd>
        </div>
        <div>
          <dt>Logical</dt>
          <dd>{fmtBytes(s.store.logicalBytes)}</dd>
        </div>
        <div>
          <dt>Saved by shared chunks</dt>
          <dd>
            {fmtBytes(s.store.savedBytes)}
            {#if saved}<span class="badge ok">{saved}</span>{/if}
          </dd>
        </div>
        <div>
          <dt>Pinned</dt>
          <dd>{fmtBytes(s.store.pinnedBytes)}</dd>
        </div>
        <div>
          <dt>Reclaimable</dt>
          <dd>{fmtBytes(s.store.reclaimableBytes)}</dd>
        </div>
        <div>
          <dt>Partial transfers</dt>
          <dd>{fmtBytes(s.partials.bytes)}</dd>
        </div>
      </dl>
      <p class="faint">
        The store holds {fmtCount(s.store.objects, 'file')}, {fmtInt(s.store.pinnedObjects)} of them pinned,
        in {fmtCount(s.store.chunks, 'chunk')}. Files are cut into chunks of about 64 KiB at
        content-defined boundaries, and a chunk that several files share is stored once.
        {fmtCount(s.partials.files, 'saved transfer')} can resume, {fmtInt(s.partials.active)} of them
        running, within a limit of {fmtBytes(s.partialsLimitBytes)}.
      </p>
    {/if}
  </div>
</section>

<style>
  p {
    margin: 0;
  }
  .body {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
</style>
