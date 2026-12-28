<script lang="ts">
  // One resource of the catalog. Each control comes from the actions that the record lists
  // for the caller, so a reader sees the same facts and none of the controls.
  import { sourceLeases } from '$lib/source-leases.svelte';
  import type { Lease } from '$lib/auth.svelte';
  import type { SourceAction } from '$lib/sources-api';
  import { goto } from '$app/navigation';
  import { fmtBytes, fmtInt, fmtRelative, fmtTime } from '$lib/format';
  import { routes } from '$lib/routes';
  import { app } from '$lib/app.svelte';
  import { sourceCatalog, type MirrorTarget } from '$lib/source-catalog.svelte';
  import { startSourceTask, taskConcerns } from '$lib/source-tasks.svelte';
  import {
    allows,
    allowsVersion,
    currentVersion,
    mirrorable,
    sourceError,
    storageFigures,
  } from '$lib/sources';
  import { acceptTerms, fetchVersion, withdrawTerms, type Resource } from '$lib/sources-api';
  import Icon from '$components/Icon.svelte';
  import PageActions from '$components/PageActions.svelte';
  import ReadNotice from '$components/ReadNotice.svelte';
  import EditDialog from './EditDialog.svelte';
  import LoadDialog from './LoadDialog.svelte';
  import MirrorDialog from './MirrorDialog.svelte';
  import RemoveDialog, { type Removal } from './RemoveDialog.svelte';
  import SchedulePanel from './SchedulePanel.svelte';
  import SourceFigures from './SourceFigures.svelte';
  import SourceTaskPanel from './SourceTaskPanel.svelte';
  import VersionDialog from './VersionDialog.svelte';

  const lease = sourceLeases();
  let { resource }: { resource: Resource } = $props();
  const id = $derived(resource.id);

  $effect(() => sourceCatalog.readUsage([id]));
  const read = $derived(sourceCatalog.usage(id));
  const usage = $derived(read.data);
  const figures = $derived(usage ? storageFigures([usage]) : null);
  const mirrors = $derived(usage?.mirrors ?? []);
  function currentMirror(m: MirrorTarget) {
    void app.datasets;
    return m.stay !== null && m.stay === app.datasetStay(m.dataset);
  }
  $effect(() => {
    void app.datasets;
    if (
      !read.loading &&
      !read.error &&
      mirrors.some((m) => {
        const stay = app.datasetStay(m.dataset);
        return stay !== null && stay !== m.stay;
      })
    )
      sourceCatalog.readUsage([id], true);
  });
  const versions = $derived(resource.versions.toReversed());
  const now = $derived(currentVersion(resource));

  const filesOf = (version: string) =>
    usage?.versions.find((v) => v.version === version)?.files ?? [];
  /** The stored bytes of a version, or null while the store lacks one of its files. */
  function storedOf(version: string): number | null {
    const files = filesOf(version);
    if (!files.length || files.some((f) => f.storedBytes == null)) return null;
    return files.reduce((n, f) => n + (f.storedBytes ?? 0), 0);
  }

  type Dialog =
    | { is: 'edit' | 'version' }
    | { is: 'load'; version: string }
    | {
        is: 'mirror';
        version?: string;
        target?: MirrorTarget;
      }
    | { is: 'remove'; removal: Removal };
  let dialog = $state.raw<Dialog | null>(null);
  const close = () => (dialog = null);
  /** Whether any version can be promoted. */
  const mayMirror = $derived(mirrorable(resource));
  const NEEDS = { edit: 'edit', version: 'add-version', load: 'load', mirror: 'mirror' } as const;
  /** The open dialog while the caller still has its action. A lost action closes it for good. */
  const shown = $derived(
    dialog &&
      allows(resource, dialog.is === 'remove' ? dialog.removal.action : NEEDS[dialog.is]) &&
      (dialog.is !== 'mirror' || mayMirror)
      ? dialog
      : null,
  );
  $effect(() => {
    if (dialog && !shown) dialog = null;
  });

  let busy = $state(false);
  let error = $state<string | null>(null);
  async function act(action: SourceAction, run: (access: Lease) => Promise<unknown>) {
    if (busy) return;
    const access = lease(() => sourceCatalog.permits([id], action));
    if (!access) return;
    busy = true;
    error = null;
    try {
      await run(access);
    } catch (e) {
      if (!access.stands()) return;
      sourceCatalog.noteFailure(e);
      error = sourceError(e);
    } finally {
      busy = false;
    }
  }
  const terms = (accept: boolean) =>
    act(accept ? 'accept-terms' : 'withdraw-terms', async (access) => {
      await (accept ? acceptTerms : withdrawTerms)(id, access.beforeSend);
      if (access.stands()) await sourceCatalog.changed();
    });
</script>

<svelte:head><title>{resource.title} | Sources | Sparkles</title></svelte:head>

<div class="page-container">
  <header class="page-head">
    <nav class="breadcrumbs" aria-label="Breadcrumbs">
      <a href={routes.sources()}>Sources</a> <span aria-hidden="true">/</span>
      <span class="mono">{id}</span>
    </nav>
    <div>
      <h1>{resource.title}</h1>
      {#if resource.description}<p class="muted">{resource.description}</p>{/if}
    </div>
    <PageActions>
      {#if allows(resource, 'edit')}
        <button class="btn" onclick={() => (dialog = { is: 'edit' })}>
          <Icon name="pencil" size={14} /> Edit
        </button>
      {/if}
      {#if allows(resource, 'delete')}
        <button
          class="btn danger"
          onclick={() => (dialog = { is: 'remove', removal: { action: 'delete' } })}
        >
          <Icon name="trash" size={14} /> Delete
        </button>
      {/if}
      {#if now && allowsVersion(resource, now, 'load')}
        <button
          class="btn primary"
          data-primary
          onclick={() => (dialog = { is: 'load', version: now.version })}
        >
          <Icon name="download" size={14} /> Load…
        </button>
      {/if}
    </PageActions>
  </header>

  {#if error}<div class="error-box" role="alert">{error}</div>{/if}

  <section class="panel" aria-labelledby="about-title">
    <div class="panel-head">
      <h2 id="about-title">Record</h2>
      <span class="badge">{resource.kind}</span>
      <span class="badge" data-testid="tier">{resource.access.tier}</span>
    </div>
    <dl class="panel-body facts">
      <div>
        <dt>Licence</dt>
        <dd>
          {#if resource.licenseUrl}<a href={resource.licenseUrl} rel="noreferrer" target="_blank"
              >{resource.license ?? resource.licenseUrl}</a
            >{:else}{resource.license ?? 'Unknown'}{/if}
          {#if resource.licenseClass}<span class="badge">{resource.licenseClass}</span>{/if}
        </dd>
      </div>
      {#if resource.attribution}
        <div>
          <dt>Attribution</dt>
          <dd>{resource.attribution}</dd>
        </div>
      {/if}
      {#if resource.homepage}
        <div>
          <dt>Homepage</dt>
          <dd>
            <a href={resource.homepage} rel="noreferrer" target="_blank">{resource.homepage}</a>
          </dd>
        </div>
      {/if}
      <div>
        <dt>Registered</dt>
        <dd>
          <span title={fmtTime(resource.created.at)}>{fmtRelative(resource.created.at)}</span> by
          <span class="mono">{resource.created.by}</span>
        </dd>
      </div>
      <div>
        <dt>Last changed</dt>
        <dd>
          <span title={fmtTime(resource.modified.at)}>{fmtRelative(resource.modified.at)}</span> by
          <span class="mono">{resource.modified.by}</span>
        </dd>
      </div>
      {#if resource.acceptance || allows(resource, 'accept-terms')}
        <div>
          <dt>Restricted terms</dt>
          <dd>
            {#if resource.acceptance}
              Accepted by <span class="mono">{resource.acceptance.by}</span>
              {fmtRelative(resource.acceptance.at)}
            {:else}Not accepted{/if}
            {#if allows(resource, 'accept-terms')}
              <button class="btn sm" disabled={busy} onclick={() => terms(true)}
                >Accept terms</button
              >
            {:else if allows(resource, 'withdraw-terms')}
              <button class="btn sm" disabled={busy} onclick={() => terms(false)}
                >Withdraw acceptance</button
              >
            {/if}
          </dd>
        </div>
      {/if}
      {#if resource.namespaces?.length}
        <div>
          <dt>Namespaces</dt>
          <dd>
            {#each resource.namespaces as n (n.prefix)}<div class="mono">
                {n.prefix}: {n.iri}
              </div>{/each}
          </dd>
        </div>
      {/if}
    </dl>
  </section>

  <SourceTaskPanel quiet filter={(t) => taskConcerns(t, id)} />

  <section class="panel" aria-labelledby="versions-title">
    <div class="panel-head">
      <h2 id="versions-title">Versions</h2>
      <span class="count-badge">{versions.length}</span>
      <span class="spacer"></span>
      {#if allows(resource, 'add-version')}
        <button class="btn sm" onclick={() => (dialog = { is: 'version' })}>Add version</button>
      {/if}
    </div>
    {#if versions.length}
      <div class="table-scroll">
        <table class="data">
          <thead>
            <tr>
              <th>Version</th><th>Added</th><th class="num">Files</th>
              <th class="num">Stored bytes</th><th class="num">Graphs</th><th></th>
            </tr>
          </thead>
          <tbody>
            {#each versions as v (v.version)}
              {@const stored = storedOf(v.version)}
              <tr>
                <td>
                  <a class="mono" href={routes.sourceVersion(id, v.version)}>{v.version}</a>
                  {#if v.retired}<span class="badge">retired</span>{:else if v === now}<span
                      class="badge ok">current</span
                    >{/if}
                  {#if filesOf(v.version).some((f) => f.pinned)}<span class="badge info"
                      >pinned</span
                    >{/if}
                </td>
                <td title={fmtTime(v.added.at)}>{fmtRelative(v.added.at)}</td>
                <td class="num">{fmtInt(v.distributions?.length ?? 0)}</td>
                <td class="num"
                  >{!usage ? '…' : stored == null ? 'Not stored' : fmtBytes(stored)}</td
                >
                <td class="num"
                  >{usage
                    ? fmtInt(usage.bindings.filter((b) => b.version === v.version).length)
                    : '…'}</td
                >
                <td class="actions">
                  <div class="cell-actions">
                    {#if allowsVersion(resource, v, 'load')}
                      <button
                        class="btn sm"
                        aria-label="Load {v.version}"
                        onclick={() => (dialog = { is: 'load', version: v.version })}>Load</button
                      >
                    {/if}
                    {#if allowsVersion(resource, v, 'fetch') && v.distributions?.length}
                      <button
                        class="btn sm"
                        aria-label="Fetch {v.version}"
                        disabled={busy}
                        onclick={() =>
                          act('fetch', (access) => {
                            const key = id;
                            return startSourceTask(
                              [key],
                              'fetch',
                              (send) => fetchVersion(key, v.version, send),
                              undefined,
                              access.beforeSend,
                            );
                          })}>Fetch</button
                      >
                    {/if}
                    {#if allowsVersion(resource, v, 'retire')}
                      <button
                        class="btn sm"
                        aria-label="Retire version {v.version}"
                        onclick={() =>
                          (dialog = {
                            is: 'remove',
                            removal: { action: 'retire', version: v.version },
                          })}>Retire version</button
                      >
                    {/if}
                  </div>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}
      <p class="panel-body faint">No version is registered.</p>
    {/if}
  </section>

  <SchedulePanel {resource} />

  <section class="panel" aria-labelledby="usage-title">
    <div class="panel-head">
      <h2 id="usage-title">Usage and storage</h2>
      <span class="spacer"></span>
      <button
        class="btn sm"
        disabled={read.loading}
        onclick={() => sourceCatalog.readUsage([id], true)}>Read again</button
      >
    </div>
    <div class="panel-body stack">
      <ReadNotice
        phase={read.phase(Date.now())}
        what="the usage"
        error={read.error}
        at={read.at}
        busy={read.loading}
        unsupported="The server does not report the usage of this resource."
        onretry={() => sourceCatalog.readUsage([id], true)}
      />
      {#if figures}<SourceFigures {figures} label="Storage of {id}" />{/if}
      {#if usage && !usage.complete}
        <p class="warn">
          The provenance of some datasets is partly unknown, so graphs may be missing.
        </p>
      {/if}
    </div>
    {#if usage?.bindings.length}
      <div class="table-scroll">
        <table class="data">
          <thead>
            <tr>
              <th>Dataset</th><th>Graph</th><th>Version</th><th class="num">Logical bytes</th>
              <th class="num">Commit</th>
            </tr>
          </thead>
          <tbody>
            {#each usage.bindings as b, i (i)}
              <tr>
                <td
                  ><a class="mono" href={routes.dataset(b.dataset, { tab: 'sources' })}
                    >{b.dataset}</a
                  ></td
                >
                <td class="mono wrap"
                  >{b.graph}
                  {#if b.mirror}<span class="badge info">mirror</span>{/if}</td
                >
                <td class="mono">{b.version}</td>
                <td class="num">{b.logicalBytes == null ? 'Unknown' : fmtBytes(b.logicalBytes)}</td>
                <td class="num">{b.commit}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if usage}
      <p class="panel-body faint">No graph that you can read was loaded from this resource.</p>
    {/if}
  </section>

  {#if resource.kind !== 'dataset'}
    <section class="panel" aria-labelledby="mirrors-title">
      <div class="panel-head">
        <h2 id="mirrors-title">Mirrors</h2>
        <span class="count-badge">{mirrors.length}</span>
        <span class="spacer"></span>
        {#if mayMirror}
          <button class="btn sm" onclick={() => (dialog = { is: 'mirror' })}>Create mirror</button>
        {/if}
      </div>
      {#if mirrors.length}
        <div class="table-scroll">
          <table class="data">
            <thead>
              <tr><th>Dataset</th><th>Graph</th><th>Version</th><th></th></tr>
            </thead>
            <tbody>
              {#each mirrors as m, i (i)}
                <tr>
                  <td
                    ><a class="mono" href={routes.dataset(m.dataset, { tab: 'sources' })}
                      >{m.dataset}</a
                    ></td
                  >
                  <td class="mono wrap">{m.graph}</td>
                  <td
                    ><span class="mono">{m.version}</span>
                    {#if now && m.version !== now.version}<span class="badge warn"
                        >behind {now.version}</span
                      >{:else}<span class="badge ok">current</span>{/if}</td
                  >
                  <td class="actions">
                    <div class="cell-actions">
                      {#if mayMirror && currentMirror(m)}
                        <button
                          class="btn sm"
                          aria-label="Promote a version to {m.dataset}"
                          onclick={() => {
                            if (currentMirror(m)) dialog = { is: 'mirror', target: m };
                          }}>Promote…</button
                        >
                      {/if}
                    </div>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <p class="panel-body faint">
          {usage ? 'No dataset that you can read mirrors this resource.' : 'Reading usage…'}
        </p>
      {/if}
    </section>
  {/if}
</div>

{#if shown?.is === 'edit'}
  <EditDialog {id} onclose={close} />
{:else if shown?.is === 'version'}
  <VersionDialog {resource} onclose={close} />
{:else if shown?.is === 'load'}
  <LoadDialog resource={id} version={shown.version} onclose={close} />
{:else if shown?.is === 'mirror'}
  <MirrorDialog
    {resource}
    version={shown.version ?? ''}
    target={shown.target ?? null}
    onclose={close}
  />
{:else if shown?.is === 'remove'}
  <RemoveDialog
    {resource}
    removal={shown.removal}
    onclose={close}
    ondone={() => {
      const deleted = dialog?.is === 'remove' && dialog.removal.action === 'delete';
      close();
      if (deleted) void goto(routes.sources());
    }}
  />
{/if}

<style>
  .facts {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 14rem), 1fr));
    gap: var(--sp-3);
    margin: 0;
  }
  dt {
    font-size: var(--fs-sm);
    color: var(--text-2);
  }
  dd {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .stack {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--sp-3);
  }
  p {
    margin: 0;
  }
  .wrap {
    overflow-wrap: anywhere;
    min-width: 12rem;
  }
  .warn {
    color: var(--warn);
  }
</style>
