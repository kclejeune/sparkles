<script lang="ts">
  // Confirmation modal with a Cancel button and a solid destructive confirm button.
  import type { Snippet } from 'svelte';
  import Modal from './Modal.svelte';

  let {
    open,
    title,
    confirmLabel = 'Remove',
    busy = false,
    onclose,
    onconfirm,
    children,
  }: {
    open: boolean;
    title: string;
    confirmLabel?: string;
    busy?: boolean;
    onclose: () => void;
    onconfirm: () => void | Promise<void>;
    children: Snippet;
  } = $props();
</script>

<Modal {open} {title} {onclose}>
  {@render children()}
  {#snippet actions()}
    <button class="btn" onclick={onclose}>Cancel</button>
    <button class="btn danger solid" disabled={busy} onclick={onconfirm}>
      {#if busy}<span class="spinner"></span>{/if}
      {confirmLabel}
    </button>
  {/snippet}
</Modal>
