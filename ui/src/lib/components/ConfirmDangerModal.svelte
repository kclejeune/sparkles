<script lang="ts">
  // Confirmation modal with a Cancel button and a solid destructive confirm button. While
  // `busy`, neither Cancel, the close button nor Escape dismisses it, and a failure passed as
  // `error` shows inside the dialog, where the page behind its backdrop cannot hide it.
  import type { Snippet } from 'svelte';
  import Modal from './Modal.svelte';

  let {
    open,
    title,
    confirmLabel = 'Remove',
    busy = false,
    disabled = false,
    error = null,
    onclose,
    onconfirm,
    children,
  }: {
    open: boolean;
    title: string;
    confirmLabel?: string;
    busy?: boolean;
    /** The confirmation is not complete, such as a name still to be typed. */
    disabled?: boolean;
    error?: string | null;
    onclose: () => void;
    onconfirm: () => void | Promise<void>;
    children: Snippet;
  } = $props();
</script>

<Modal {open} {title} {onclose} closeDisabled={busy}>
  {@render children()}
  {#if error}<div class="error-box" role="alert">{error}</div>{/if}
  {#snippet actions()}
    <button class="btn" onclick={onclose} disabled={busy}>Cancel</button>
    <button class="btn danger solid" disabled={busy || disabled} onclick={onconfirm}>
      {#if busy}<span class="spinner"></span>{/if}
      {confirmLabel}
    </button>
  {/snippet}
</Modal>
