<script lang="ts">
  import type { ServerInstances } from '$lib/api';
  import { desktop, environmentLabel as label } from '$lib/instances.svelte';
  import { isWorkbenchUrl } from '$lib/deployment';
  import Modal from './Modal.svelte';

  let { instances }: { instances: ServerInstances | null } = $props();
  const peers = $derived(
    Array.isArray(instances?.peers)
      ? instances.peers.filter((peer) => desktop || isWorkbenchUrl(peer?.uiBase))
      : [],
  );
  let open = $state(false);
  let connecting = $state(false);
  let failed = $state(false);

  async function connect(id: string) {
    if (!desktop || connecting) return;
    connecting = true;
    failed = false;
    try {
      if ((await desktop.connect(id)).ok) open = false;
      else failed = true;
    } catch {
      failed = true;
    } finally {
      connecting = false;
    }
  }
</script>

{#if instances?.current && (peers.length || desktop)}
  <button class="btn sm instance-switcher" aria-haspopup="dialog" onclick={() => (open = true)}>
    <span class="name">{instances.current.name}</span>
    {#if instances.current.environment}<strong>{label(instances.current.environment)}</strong>{/if}
    <span aria-hidden="true">▾</span>
  </button>
  <Modal bind:open title="Switch instance">
    {#if desktop}
      <p>{instances.current.name} · {instances.current.uiBase}</p>
      {#if failed}<p role="alert">
          The instance did not open. The current window is unchanged.
        </p>{/if}
    {/if}
    <nav aria-label={desktop ? 'Available instances' : 'Published instances'}>
      {#each peers as peer (peer.id)}
        {#if desktop}
          <button class="btn choice" disabled={connecting} onclick={() => connect(peer.id)}>
            <span>{peer.name} <strong>{label(peer.environment)}</strong></span>
            <small>{peer.uiBase}</small>
          </button>
        {:else}
          <a href={peer.uiBase} rel="noreferrer" referrerpolicy="no-referrer" data-sveltekit-reload>
            <span>{peer.name} <strong>{label(peer.environment)}</strong></span>
            <small>{peer.uiBase}</small>
          </a>
        {/if}
      {/each}
    </nav>
  </Modal>
{/if}

<style>
  .name {
    max-width: 12ch;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .choice,
  a {
    display: grid;
    gap: var(--sp-1);
    padding: var(--sp-3);
    border-radius: var(--r);
    overflow-wrap: anywhere;
  }
  a:hover,
  a:focus-visible {
    background: var(--surface-2);
  }
  small {
    color: var(--text-2);
  }
  strong {
    font-size: var(--fs-sm);
    text-transform: capitalize;
  }
</style>
