<script lang="ts">
  import { deploymentPath } from '$lib/deployment';
  // One immutable version of a resource: its files with their digests and stored bytes, its
  // licence obligations, and the graphs that hold it.
  import { sourceLeases } from '$lib/source-leases.svelte';
  import { untrack } from 'svelte';
  import { goto } from '$app/navigation';
  import { fmtBytes, fmtRelative, fmtTime } from '$lib/format';
  import { DatasetRead } from '$lib/read-state.svelte';
  import { routes } from '$lib/routes';
  import { sourceCatalog } from '$lib/source-catalog.svelte';
  import { startSourceTask, taskConcerns } from '$lib/source-tasks.svelte';
  import {
    addressable,
    allows,
    allowsVersion,
    currentVersion,
    lockResources,
    mirrorable,
    pinnedBy,
    sourceError,
  } from '$lib/sources';
  import {
    fetchVersion,
    importLock,
    licenseReport,
    noticePath,
    type LicenseReport,
    type Resource,
    type ResourceVersion,
    type SourceImportLock,
  } from '$lib/sources-api';
  import Icon from '$components/Icon.svelte';
  import PageActions from '$components/PageActions.svelte';
  import ReadNotice from '$components/ReadNotice.svelte';
  import BundleDialog from './BundleDialog.svelte';
  import LoadDialog from './LoadDialog.svelte';
  import MirrorDialog from './MirrorDialog.svelte';
  import RemoveDialog, { type Removal } from './RemoveDialog.svelte';
  import SourceTaskPanel from './SourceTaskPanel.svelte';

  const lease = sourceLeases();
  let { resource, version }: { resource: Resource; version: ResourceVersion } = $props();
  const id = $derived(resource.id);
  const v = $derived(version.version);
  const current = $derived(currentVersion(resource)?.version === v);

  $effect(() => sourceCatalog.readUsage([id]));
  const read = $derived(sourceCatalog.usage(id));
  const files = $derived(read.data?.versions.find((x) => x.version === v)?.files);
  const graphs = $derived((read.data?.bindings ?? []).filter((b) => b.version === v));
  const pins = $derived(pinnedBy(sourceCatalog.resources, id, v));

  const license = new DatasetRead<LicenseReport>(
    (key, signal, retry) => licenseReport(id, key, { signal, retry }),
    Number.POSITIVE_INFINITY,
  );
  $effect(() => {
    // an edit of the record can change its licence
    void resource.modified.at;
    const key = v;
    untrack(() =>
      license.load(key).then(() => {
        if (license.error) sourceCatalog.noteFailure(license.error);
      }),
    );
    return () => license.stop();
  });

  type Dialog = { is: 'load' | 'mirror' | 'bundle' } | { is: 'remove'; removal: Removal };
  let dialog = $state.raw<Dialog | null>(null);
  const close = () => (dialog = null);
  // An install loads the pinned imports beside the version, so it needs the grant on each. The
  // record leaves out hidden imports, so only the import lock tells what an install loads.
  const lock = new DatasetRead<SourceImportLock>(
    (key, signal) => importLock(id, key, { signal }),
    Number.POSITIVE_INFINITY,
  );
  const locks = $derived(
    resource.kind === 'vocabulary' && addressable(v) && allowsVersion(resource, version, 'load'),
  );
  async function readLock(key: string) {
    await lock.load(key);
    if (lock.error) sourceCatalog.noteFailure(lock.error);
  }
  $effect(() => {
    // a change of the grants can hide an import, and an edit can replace the version
    void [sourceCatalog.grants, resource.modified.at, id];
    const key = locks ? v : null;
    untrack(() => {
      lock.clear();
      if (key !== null) void readLock(key);
    });
    return () => lock.stop();
  });
  const bundled = $derived(lock.data && lockResources(lock.data));
  const mayInstall = $derived(locks && !!bundled && sourceCatalog.permits(bundled, 'load'));
  function offers(d: Dialog): boolean {
    // while the lock is read again the dialog stays open and cannot be submitted
    if (d.is === 'bundle') return mayInstall || (locks && lock.loading);
    if (d.is === 'mirror') return mirrorable(resource);
    return allows(resource, d.is === 'remove' ? d.removal.action : d.is);
  }
  /** The open dialog while the caller still has its action. A lost action closes it for good. */
  const shown = $derived(dialog && offers(dialog) ? dialog : null);
  $effect(() => {
    if (dialog && !shown) dialog = null;
  });
  let busy = $state(false);
  let error = $state<string | null>(null);
  async function fetchFiles() {
    if (busy) return;
    const access = lease(() => sourceCatalog.permits([id], 'fetch'));
    if (!access) return;
    busy = true;
    error = null;
    try {
      const [r, n] = [id, v];
      await startSourceTask(
        [r],
        'fetch',
        (send) => fetchVersion(r, n, send),
        undefined,
        access.beforeSend,
      );
    } catch (e) {
      if (access.stands()) error = sourceError(e);
    } finally {
      busy = false;
    }
  }
</script>

<svelte:head><title>{resource.title} {v} | Sources | Sparkles</title></svelte:head>

<div class="page-container">
  <header class="page-head">
    <nav class="breadcrumbs" aria-label="Breadcrumbs">
      <a href={routes.sources()}>Sources</a> <span aria-hidden="true">/</span>
      <a class="mono" href={routes.source(id)}>{id}</a> <span aria-hidden="true">/</span>
      <span class="mono">{v}</span>
    </nav>
    <div>
      <h1>
        {resource.title}
        {v}
        {#if version.retired}<span class="badge">retired</span>{:else if current}<span
            class="badge ok">current</span
          >{/if}
      </h1>
      <p class="muted">
        Added {fmtRelative(version.added.at)} by
        <span class="mono">{version.added.by}</span>{version.issued
          ? `, issued ${version.issued}`
          : ''}.
        {#if version.retired}Retired {fmtTime(version.retired.at)} by
          <span class="mono">{version.retired.by}</span>.{/if}
      </p>
    </div>
    <PageActions>
      {#if allowsVersion(resource, version, 'fetch') && version.distributions?.length}
        <button class="btn" disabled={busy} onclick={fetchFiles}>Fetch files</button>
      {/if}
      {#if allowsVersion(resource, version, 'mirror')}
        <button class="btn" onclick={() => (dialog = { is: 'mirror' })}>Mirror…</button>
      {/if}
      {#if mayInstall}
        <button class="btn" onclick={() => (dialog = { is: 'bundle' })}>Install bundle…</button>
      {/if}
      {#if allowsVersion(resource, version, 'retire')}
        <button
          class="btn"
          onclick={() => (dialog = { is: 'remove', removal: { action: 'retire', version: v } })}
          >Retire version…</button
        >
      {/if}
      {#if allowsVersion(resource, version, 'remove-version')}
        <button
          class="btn danger"
          onclick={() =>
            (dialog = { is: 'remove', removal: { action: 'remove-version', version: v } })}
          >Remove version…</button
        >
      {/if}
      {#if allowsVersion(resource, version, 'load')}
        <button class="btn primary" data-primary onclick={() => (dialog = { is: 'load' })}>
          <Icon name="download" size={14} /> Load…
        </button>
      {/if}
    </PageActions>
  </header>

  {#if error}<div class="error-box" role="alert">{error}</div>{/if}
  {#if locks && lock.error !== null}
    <p class="muted">
      The bundle of this version cannot be installed. {sourceError(lock.error)}
      <button class="btn sm" disabled={lock.loading} onclick={() => void readLock(v)}
        >Check again</button
      >
    </p>
  {/if}
  {#if version.notes}<p>{version.notes}</p>{/if}

  <SourceTaskPanel quiet filter={(t) => taskConcerns(t, id)} />

  <section class="panel" aria-labelledby="files-title">
    <div class="panel-head">
      <h2 id="files-title">Files</h2>
      <span class="count-badge">{version.distributions?.length ?? 0}</span>
    </div>
    {#if version.distributions?.length}
      <div class="table-scroll">
        <table class="data">
          <thead>
            <tr>
              <th>URL</th><th>SHA-256</th><th>Media type</th><th class="num">Raw bytes</th>
              <th class="num">Stored bytes</th>
            </tr>
          </thead>
          <tbody>
            {#each version.distributions as d, i (i)}
              {@const f = files?.find((x) => x.url === d.url && x.sha256 === d.sha256)}
              {@const size = f?.logicalBytes ?? d.byteSize}
              <tr>
                <td class="mono wrap">{d.url}</td>
                <td class="mono digest"
                  >{#if d.sha256}{d.sha256}{:else}<span class="badge warn">not pinned</span
                    >{/if}</td
                >
                <td class="mono">{d.mediaType ?? 'Unknown'}</td>
                <td class="num">{size == null ? 'Unknown' : fmtBytes(size)}</td>
                <td class="num"
                  >{!read.data
                    ? read.error
                      ? 'Unknown'
                      : '…'
                    : f?.storedBytes == null
                      ? 'Not stored'
                      : fmtBytes(f.storedBytes)}
                  {#if f?.pinned}<span class="badge info">pinned</span>{/if}</td
                >
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}
      <p class="panel-body faint">The version lists no files.</p>
    {/if}
  </section>

  <section class="panel" aria-labelledby="licence-title">
    <div class="panel-head">
      <h2 id="licence-title">Licence</h2>
      {#if license.data}<span class="badge">{license.data.class}</span>{/if}
      <span class="spacer"></span>
      <a class="btn sm" href={deploymentPath(noticePath(id, v))} target="_blank" rel="noreferrer"
        >NOTICE</a
      >
    </div>
    <div class="panel-body stack">
      <ReadNotice
        phase={license.phase(0)}
        what="the licence report"
        error={license.error}
        at={license.at}
        busy={license.loading}
        unsupported="The server does not report the licence of this version."
        onretry={() => void license.load(v)}
      />
      {#if license.data}
        <p>
          {license.data.redistributable
            ? 'The data may be redistributed under these terms.'
            : license.data.verdict === 'refuse'
              ? 'The data may not be redistributed, and the server refuses its export.'
              : 'The data may not be redistributed. The server warns on its export.'}
        </p>
        <ul>
          {#each license.data.obligations as o, i (i)}
            <li>
              <span class="mono">{o.resource} {o.version}</span>: {o.license ?? 'unknown licence'}
              <span class="badge">{o.class}</span>
              {o.attribution ?? ''}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  {#if version.imports?.length || version.graphs?.length}
    <section class="panel" aria-labelledby="built-title">
      <div class="panel-head"><h2 id="built-title">Built from</h2></div>
      <ul class="panel-body">
        {#each version.imports ?? [] as p (`${p.resource} ${p.version}`)}
          <li>
            Imports <a class="mono" href={routes.sourceVersion(p.resource, p.version)}
              >{p.resource} {p.version}</a
            >
          </li>
        {/each}
        {#each version.graphs ?? [] as g (g.graph)}
          <li>
            Graph <span class="mono">{g.graph}</span>
            {#each g.sources ?? [] as p (`${p.resource} ${p.version}`)}
              from <a class="mono" href={routes.sourceVersion(p.resource, p.version)}
                >{p.resource} {p.version}</a
              >
            {/each}
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  <section class="panel" aria-labelledby="consumers-title">
    <div class="panel-head">
      <h2 id="consumers-title">Used by</h2>
      <span class="count-badge">{graphs.length + pins.length}</span>
    </div>
    {#if graphs.length || pins.length}
      <ul class="panel-body">
        {#each graphs as b, i (i)}
          <li>
            <a class="mono" href={routes.dataset(b.dataset, { tab: 'sources' })}>{b.dataset}</a>,
            graph <span class="mono">{b.graph}</span>, commit {b.commit}
            {#if b.mirror}<span class="badge info">mirror</span>{/if}
          </li>
        {/each}
        {#each pins as p (`${p.resource} ${p.version}`)}
          <li>
            Catalog record <a class="mono" href={routes.sourceVersion(p.resource, p.version)}
              >{p.resource} {p.version}</a
            >
          </li>
        {/each}
      </ul>
    {:else}
      <p class="panel-body faint">
        {read.data
          ? 'No graph or record that you can see uses this version.'
          : read.error
            ? 'The usage could not be read.'
            : 'Reading usage…'}
      </p>
    {/if}
  </section>
</div>

{#if shown?.is === 'load'}
  <LoadDialog resource={id} version={v} onclose={close} />
{:else if shown?.is === 'mirror'}
  <MirrorDialog {resource} version={v} onclose={close} />
{:else if shown?.is === 'bundle'}
  <BundleDialog {id} version={v} resources={bundled} onclose={close} />
{:else if shown?.is === 'remove'}
  <RemoveDialog
    {resource}
    removal={shown.removal}
    onclose={close}
    ondone={() => {
      const removed = dialog?.is === 'remove' && dialog.removal.action === 'remove-version';
      close();
      if (removed) void goto(routes.source(id));
    }}
  />
{/if}

<style>
  .stack {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  p {
    margin: 0;
  }
  ul {
    display: grid;
    gap: var(--sp-1);
    margin: 0;
    padding-block: var(--sp-3);
    list-style: none;
  }
  .stack ul {
    padding: 0;
  }
  li {
    overflow-wrap: anywhere;
  }
  .wrap,
  .digest {
    overflow-wrap: anywhere;
    min-width: 12rem;
  }
  .digest {
    font-size: var(--fs-sm);
  }
</style>
