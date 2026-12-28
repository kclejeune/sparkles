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
      'tw:fixed tw:top-1/2 tw:left-1/2 tw:z-50 tw:grid tw:max-h-[calc(100dvh-2*var(--sp-6))] tw:w-full tw:max-w-[min(460px,calc(100vw-2*var(--sp-4)))] tw:-translate-x-1/2 tw:-translate-y-1/2 tw:gap-sp-3 tw:overflow-y-auto tw:rounded-lg tw:border tw:border-border tw:bg-surface tw:p-sp-4 tw:text-foreground tw:shadow-modal tw:outline-none',
      className,
    )}
    {...restProps}
  >
    {@render children?.()}
    {#if showCloseButton}
      <DialogPrimitive.Close
        type="button"
        data-slot="dialog-close"
        aria-label={closeLabel}
        class="tw:absolute tw:top-sp-3 tw:right-sp-3 tw:inline-flex tw:h-ctl-sm tw:w-ctl-sm tw:cursor-pointer tw:items-center tw:justify-center tw:rounded-md tw:border tw:border-transparent tw:bg-transparent tw:text-muted-foreground tw:transition-colors tw:hover:bg-hover tw:hover:text-foreground tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-ring tw:disabled:pointer-events-none tw:disabled:opacity-50"
      >
        <Icon name="x" size={14} />
        <span class="tw:sr-only">{closeLabel}</span>
      </DialogPrimitive.Close>
    {/if}
  </DialogPrimitive.Content>
</DialogPrimitive.Portal>
