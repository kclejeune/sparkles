<script lang="ts">
  // The server page's Registries section, for server administrators: the built-in source
  // registries, which can be turned off or read from a mirror, and the registries of the
  // server's own. Each change is one write of the layered `registries` kind, so a reset goes
  // back to the server's configuration or to the public address.
  import { onMount } from 'svelte';
  import * as api from '$lib/api';
  import {
    ADAPTERS,
    adapterLabel,
    endpointProblem,
    fieldWrite,
    newRegistryPatch,
    REGISTRIES_URL,
    registryPath,
    registryRows,
    type FieldWrite,
    type RegistryRow,
  } from '$lib/registries-settings';
  import { kindWritable, runKindWrite } from '$lib/server-settings';
  import { fieldInfo, patchKind, readKind, resetKind, type SettingsKind } from '$lib/settings';
  import { listRegistries, type SourceRegistries } from '$lib/sources-api';
  import ConfirmDangerModal from './ConfirmDangerModal.svelte';
  import FieldSource from './FieldSource.svelte';
  import Icon from './Icon.svelte';
  import SettingsAddForm from './SettingsAddForm.svelte';

  let kind = $state.raw<SettingsKind | null>(null);
  let listed = $state.raw<SourceRegistries | null>(null);
  let error = $state<string | null>(null);
  /** Undefined until the server's policy was read. */
  let policy = $state<boolean | null | undefined>(undefined);
  let busy = $state(false);

  /** The registry whose endpoint is being edited, and the text of the field. */
  let editing = $state<string | null>(null);
  let endpoint = $state('');
  let endpointError = $state<string | null>(null);

  let addOpen = $state(false);
  let add = $state(emptyForm());
  let addError = $state<string | null>(null);
  let removing = $state<RegistryRow | null>(null);

  const writable = $derived(policy === true);
  const rows = $derived(registryRows(kind, listed));
  /** The configuration can lock the whole map, and then no registry can be added. */
  const mapLocked = $derived(!!kind && fieldInfo(kind, 'registries').locked);
  const placeholder = $derived(ADAPTERS.find((a) => a.kind === add.kind)?.placeholder);

  function emptyForm() {
    return { name: '', title: '', kind: 'ontoportal', endpoint: '' };
  }

  async function load() {
    try {
      // the list says which registries are built in, and their public addresses
      [kind, listed] = await Promise.all([readKind(REGISTRIES_URL), listRegistries()]);
      error = null;
    } catch (e) {
      error = api.errorMessage(e);
    }
  }
  async function loadPolicy(fresh = false) {
    policy = undefined;
    policy = await kindWritable('registries', fresh);
  }
  onMount(() => {
    void load();
    void loadPolicy();
  });

  async function write(what: string, failed: string, change: FieldWrite): Promise<boolean> {
    busy = true;
    try {
      return await runKindWrite({
        etag: kind?.etag,
        what,
        failed,
        staleTitle: 'The registries changed elsewhere',
        mutate: (etag) =>
          'reset' in change
            ? resetKind(REGISTRIES_URL, change.reset, etag)
            : patchKind(REGISTRIES_URL, change.patch, etag),
        onSaved: (next) => (kind = next),
        onStale: load,
      });
    } finally {
      busy = false;
    }
  }

  async function toggle(r: RegistryRow, box: HTMLInputElement) {
    if (!kind) return;
    const on = box.checked;
    await write(
      on ? `${r.title} can be browsed` : `${r.title} is turned off`,
      `Could not change ${r.title}`,
      fieldWrite(kind, registryPath(r.name, 'enabled'), on, true),
    );
    // a refused change leaves the box as the server has it
    box.checked = rows.find((x) => x.name === r.name)?.enabled ?? r.enabled;
  }

  function edit(r: RegistryRow) {
    editing = r.name;
    endpoint = r.endpoint;
    endpointError = null;
  }

  async function saveEndpoint(e: SubmitEvent, r: RegistryRow) {
    e.preventDefault();
    if (!kind) return;
    endpointError = endpointProblem(endpoint);
    if (endpointError) return;
    const saved = await write(
      `Changed the endpoint of ${r.title}`,
      `Could not change the endpoint of ${r.title}`,
      fieldWrite(kind, registryPath(r.name, 'endpoint'), endpoint.trim(), r.defaultEndpoint),
    );
    if (saved) editing = null;
  }

  async function resetField(r: RegistryRow, field: 'endpoint' | 'enabled') {
    await write(`Reset ${r.title}`, `Could not reset ${r.title}`, {
      reset: registryPath(r.name, field),
    });
  }

  async function addRegistry(e: SubmitEvent) {
    e.preventDefault();
    const names = rows.map((r) => r.name);
    const made = newRegistryPatch(names, add);
    if ('error' in made) {
      addError = made.error;
      return;
    }
    addError = null;
    const name = add.name.trim();
    if (await write(`Added registry ${name}`, `Could not add registry ${name}`, made)) {
      addOpen = false;
      add = emptyForm();
    }
  }

  async function remove() {
    const r = removing;
    if (!r) return;
    const gone = await write(`Removed registry ${r.name}`, `Could not remove ${r.name}`, {
      reset: registryPath(r.name),
    });
    if (gone) removing = null;
  }
</script>

<section
  class="panel"
  id="registries"
  aria-labelledby="registries-title"
  data-testid="registries-section"
>
  <div class="panel-head">
    <h2 id="registries-title">Registries</h2>
    {#if rows.length}
      <span class="badge">{rows.filter((r) => r.enabled).length} of {rows.length} on</span>
    {/if}
    <span class="spacer"></span>
    <button
      class="btn sm"
      disabled={busy || !kind || !writable || mapLocked}
      title={mapLocked ? 'The server configuration locks the registries' : undefined}
      onclick={() => (addOpen = !addOpen)}><Icon name="plus" size={13} /> Add registry</button
    >
    <button
      class="btn ghost icon sm"
      aria-label="Reload registries"
      onclick={() => {
        void load();
        void loadPolicy(true);
      }}><Icon name="refresh" size={13} /></button
    >
  </div>
  <div class="panel-body">
    <p class="faint intro">
      The Sources page browses these registries. An endpoint of its own points a registry at a
      mirror, and a reset returns to the public address.
    </p>
    {#if policy === false || policy === null}
      <p class="faint intro" data-testid="registries-read-only">
        <Icon name="lock" size={12} />
        {policy === null
          ? 'Could not read whether this server accepts changes to the registries, so they are shown read-only.'
          : 'This server does not accept changes to the registries, so they are shown read-only.'}
      </p>
    {/if}
    {#if mapLocked}
      <p class="faint intro" data-testid="registries-locked">
        <Icon name="lock" size={12} />
        The server configuration locks the registries, so none can be added, changed or removed here.
      </p>
    {/if}
    {#if error}
      <div class="error-box" role="alert">
        <strong>Could not load the registries.</strong>
        {error}
        <button type="button" class="btn sm" onclick={() => void load()}>Retry</button>
      </div>
    {/if}
    {#if addOpen && writable && !mapLocked}
      <SettingsAddForm
        label="Add a registry"
        {busy}
        error={addError}
        note="A registry that needs a key reads it from a credential file that the operator places in the data directory."
        onsubmit={addRegistry}
        oncancel={() => (addOpen = false)}
      >
        <label class="field"
          >Type
          <select class="select" bind:value={add.kind}>
            {#each ADAPTERS as a (a.kind)}<option value={a.kind}>{a.label}</option>{/each}
          </select>
        </label>
        <label class="field"
          >Name <input class="input mono" bind:value={add.name} placeholder="my-portal" /></label
        >
        <label class="field"
          >Title <input class="input" bind:value={add.title} placeholder="Optional" /></label
        >
        <label class="field grow"
          >Endpoint <input class="input mono" bind:value={add.endpoint} {placeholder} /></label
        >
      </SettingsAddForm>
    {/if}
    {#if rows.length}
      <div class="scroll-x">
        <table class="data">
          <thead>
            <tr><th>On</th><th>Registry</th><th>Endpoint</th><th></th></tr>
          </thead>
          <tbody>
            {#each rows as r (r.name)}
              <tr data-registry={r.name}>
                <td>
                  <input
                    type="checkbox"
                    aria-label="Browse {r.title}"
                    checked={r.enabled}
                    disabled={!writable || busy || r.enabledInfo.locked}
                    onchange={(e) => void toggle(r, e.currentTarget)}
                  />
                </td>
                <td>
                  <div>{r.title}</div>
                  <div class="small faint">
                    <span class="mono">{r.name}</span>{adapterLabel(r.kind) === r.title
                      ? ''
                      : ` · ${adapterLabel(r.kind)}`}
                  </div>
                  <FieldSource
                    info={r.enabledInfo}
                    label="{r.title} on or off"
                    canEdit={writable}
                    {busy}
                    onreset={() => void resetField(r, 'enabled')}
                  />
                </td>
                <td class="endpoint">
                  {#if r.kind === 'bundled'}
                    <span class="faint">Needs no network</span>
                  {:else if editing === r.name}
                    <form class="edit" onsubmit={(e) => void saveEndpoint(e, r)}>
                      <input
                        class="input mono"
                        aria-label="Endpoint of {r.title}"
                        bind:value={endpoint}
                        placeholder={r.defaultEndpoint}
                      />
                      <button class="btn primary sm" type="submit" disabled={busy}>Save</button>
                      <button class="btn sm" type="button" onclick={() => (editing = null)}
                        >Cancel</button
                      >
                      {#if endpointError}<p class="bad small">{endpointError}</p>{/if}
                    </form>
                  {:else}
                    <span class="mono wrap">{r.endpoint}</span>
                    {#if r.defaultEndpoint && r.defaultEndpoint !== r.endpoint}
                      <span class="badge info" title="The public address is {r.defaultEndpoint}"
                        >mirror</span
                      >
                    {/if}
                    <FieldSource
                      info={r.endpointInfo}
                      label="the endpoint of {r.title}"
                      canEdit={writable && r.endpointResettable}
                      {busy}
                      onreset={() => void resetField(r, 'endpoint')}
                    />
                  {/if}
                </td>
                <td class="actions">
                  {#if r.kind !== 'bundled' && editing !== r.name}
                    <button
                      class="btn sm"
                      disabled={!writable || busy || r.endpointInfo.locked}
                      aria-label="Change the endpoint of {r.title}"
                      onclick={() => edit(r)}>{r.builtin ? 'Set mirror…' : 'Edit…'}</button
                    >
                  {/if}
                  {#if r.removable}
                    <button
                      class="btn danger sm"
                      disabled={!writable || busy}
                      aria-label="Remove registry {r.name}"
                      onclick={() => (removing = r)}><Icon name="trash" size={12} /> Remove</button
                    >
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if !error}
      <p class="faint">Loading…</p>
    {/if}
  </div>
</section>

<ConfirmDangerModal
  open={removing !== null}
  title="Remove registry {removing?.name ?? ''}?"
  {busy}
  onclose={() => (removing = null)}
  onconfirm={remove}
>
  <p>Resources that were registered from it stay in the catalog.</p>
</ConfirmDangerModal>

<style>
  p {
    margin: 0;
  }
  .intro {
    margin: 0 0 var(--sp-2);
  }
  .small {
    font-size: var(--fs-sm);
  }
  .bad {
    color: var(--danger);
  }
  .wrap {
    overflow-wrap: anywhere;
  }
  .endpoint {
    min-width: 18rem;
  }
  .edit {
    display: flex;
    flex-wrap: wrap;
    gap: var(--sp-2);
  }
  .edit > input {
    flex: 1 1 16rem;
  }
  .edit > p {
    flex-basis: 100%;
  }
  .actions {
    white-space: nowrap;
    text-align: right;
  }
</style>
