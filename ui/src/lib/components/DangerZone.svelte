<script lang="ts">
  import { desktop, instances } from '$lib/instances.svelte';

  let busy = $state(false);
  let message = $state('');
  let error = $state('');
  async function start(action: 'config' | 'wipe') {
    if (!desktop || !instances.list?.reset || busy) return;
    busy = true;
    let accepted = false;
    error = '';
    message = 'Review the changes in Sparkles Desktop.';
    try {
      const preview = await desktop.resetPreview(action);
      if (preview.status === 204) {
        message = 'Cancelled. No changes were made.';
        return;
      }
      if (!preview.ok) throw new Error();
      const { id } = await preview.json();
      if (typeof id !== 'string' || !id || !instances.list?.reset) throw new Error();
      const result = await desktop.resetCommit(id);
      if (result.status !== 202) throw new Error();
      accepted = true;
      message = 'Desktop is closing this workspace. Check the native window for the result.';
    } catch {
      message = '';
      error = 'Desktop could not confirm the request. Check the workspace and start a new preview.';
    } finally {
      if (!accepted) busy = false;
    }
  }
</script>

{#if desktop && instances.list?.reset === true}
  <section class="panel" aria-labelledby="danger-heading">
    <div class="panel-head"><h2 id="danger-heading">Danger Zone</h2></div>
    <div class="panel-body">
      <p>Reset Desktop preferences and recent workspaces for this layout. Keep all datasets.</p>
      <button class="btn danger solid" disabled={busy} onclick={() => start('config')}
        >Reset Config…</button
      >
      <p>
        Delete every dataset, index and revision in {instances.list.current.name}. Recovery requires
        a backup.
      </p>
      <button class="btn danger solid" disabled={busy} onclick={() => start('wipe')}
        >Wipe Data…</button
      >
      {#if message}<p role="status">{message}</p>{/if}
      {#if error}<p role="alert">{error}</p>{/if}
    </div>
  </section>
{/if}
