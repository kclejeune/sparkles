<script lang="ts">
  // The server page's Network section, for server administrators: the switch that stops every
  // outbound request. `--offline` and the server's configuration lock it, and the row then
  // shows the lock in place of a control.
  import { onMount } from 'svelte';
  import * as api from '$lib/api';
  import { fieldWrite, OUTBOUND_URL } from '$lib/registries-settings';
  import { kindWritable, runKindWrite } from '$lib/server-settings';
  import { fieldInfo, patchKind, readKind, resetKind, type SettingsKind } from '$lib/settings';
  import SettingRow from './SettingRow.svelte';

  let kind = $state.raw<SettingsKind | null>(null);
  let error = $state<string | null>(null);
  let writable = $state(false);
  let busy = $state(false);

  const offline = $derived(kind?.effective.disabled === true);
  const info = $derived(kind && fieldInfo(kind, 'disabled'));

  async function load() {
    try {
      kind = await readKind(OUTBOUND_URL);
      error = null;
    } catch (e) {
      error = api.errorMessage(e);
    }
  }
  onMount(() => {
    void load();
    void kindWritable('outbound').then((w) => (writable = w === true));
  });

  async function write(what: string, mutate: (etag?: string) => Promise<SettingsKind>) {
    busy = true;
    try {
      await runKindWrite({
        etag: kind?.etag,
        what,
        failed: 'Could not change the offline mode',
        staleTitle: 'The network settings changed elsewhere',
        mutate,
        onSaved: (next) => (kind = next),
        onStale: load,
      });
    } finally {
      busy = false;
    }
  }

  function toggle(box: HTMLInputElement) {
    if (!kind) return;
    const on = box.checked;
    const change = fieldWrite(kind, 'disabled', on, false);
    void write(on ? 'The server is offline' : 'The server makes outbound requests again', (etag) =>
      'reset' in change
        ? resetKind(OUTBOUND_URL, change.reset, etag)
        : patchKind(OUTBOUND_URL, change.patch, etag),
    ).finally(() => {
      // a refused change leaves the box as the server has it
      box.checked = offline;
    });
  }
</script>

<section class="panel" id="network" aria-labelledby="network-title" data-testid="network-section">
  <div class="panel-head">
    <h2 id="network-title">Network</h2>
    {#if kind}
      <span class="badge {offline ? 'warn' : 'ok'}">{offline ? 'offline' : 'online'}</span>
    {/if}
  </div>
  <div class="panel-body">
    {#if error}
      <div class="error-box" role="alert">
        <strong>Could not load the network settings.</strong>
        {error}
        <button type="button" class="btn sm" onclick={() => void load()}>Retry</button>
      </div>
    {:else if kind && info}
      <SettingRow
        id="offline-mode"
        label="Offline mode"
        help="Refuses every outbound request: SERVICE, LOAD, owl:imports, registries, source downloads, notifications, change feeds, remote backups and model providers. Files and the bundled vocabularies keep working."
        {info}
        canEdit={writable}
        {busy}
        onreset={() =>
          void write('The offline mode follows the server configuration again', (etag) =>
            resetKind(OUTBOUND_URL, 'disabled', etag),
          )}
      >
        <input
          id="offline-mode"
          type="checkbox"
          checked={offline}
          disabled={!writable || busy || info.locked}
          onchange={(e) => toggle(e.currentTarget)}
        />
      </SettingRow>
    {:else}
      <p class="faint">Loading…</p>
    {/if}
  </div>
</section>

<style>
  p {
    margin: 0;
  }
</style>
