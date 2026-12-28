<script lang="ts">
  import { Dialog as DialogPrimitive } from 'bits-ui';
  import type { Snippet } from 'svelte';
  import Icon from '$components/Icon.svelte';
  import { cn, type WithoutChildrenOrChild } from '$lib/utils';
  import DialogOverlay from './dialog-overlay.svelte';
  import { focusInitialDialogElement } from './focus';

  let {
    ref = $bindable(null),
    class: className,
    portalProps,
    showCloseButton = true,
    closeLabel = 'Close',
    onOpenAutoFocus,
    children,
    ...restProps
  }: WithoutChildrenOrChild<DialogPrimitive.ContentProps> & {
    portalProps?: DialogPrimitive.PortalProps;
    showCloseButton?: boolean;
    closeLabel?: string;
    children?: Snippet;
  } = $props();

  function handleOpenAutoFocus(event: Event) {
    onOpenAutoFocus?.(event);
    if (event.defaultPrevented) return;
    event.preventDefault();
    focusInitialDialogElement(ref);
  }
</script>

<DialogPrimitive.Portal {...portalProps}>
  <DialogOverlay />
  <DialogPrimitive.Content
    bind:ref
    data-slot="dialog-content"
    tabindex={-1}
    onOpenAutoFocus={handleOpenAutoFocus}
    class={cn(
      'fixed top-1/2 left-1/2 z-50 grid max-h-[calc(100dvh-2*var(--sp-6))] w-full max-w-[min(460px,calc(100vw-2*var(--sp-4)))] -translate-x-1/2 -translate-y-1/2 gap-sp-3 overflow-y-auto rounded-lg border border-border bg-surface p-sp-4 text-foreground shadow-modal outline-none',
      className,
    )}
    {...restProps}
  >
    {@render children?.()}
    {#if showCloseButton}
      <DialogPrimitive.Close
        data-slot="dialog-close"
        aria-label={closeLabel}
        class="absolute top-sp-3 right-sp-3 inline-flex h-ctl-sm w-ctl-sm cursor-pointer items-center justify-center rounded-md border border-transparent bg-transparent text-muted-foreground transition-colors hover:bg-hover hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-50"
      >
        <Icon name="x" size={14} />
        <span class="sr-only">{closeLabel}</span>
      </DialogPrimitive.Close>
    {/if}
  </DialogPrimitive.Content>
</DialogPrimitive.Portal>
