<script lang="ts" module>
  import type { VariantProps } from 'tailwind-variants';
  import { tv } from '$lib/utils';

  export const sheetVariants = tv({
    base: 'tw:fixed tw:z-50 tw:flex tw:flex-col tw:overflow-hidden tw:bg-surface tw:text-foreground tw:shadow-modal tw:outline-none',
    variants: {
      side: {
        right:
          'tw:inset-y-0 tw:right-0 tw:h-dvh tw:w-[min(480px,94vw)] tw:max-w-full tw:border-l tw:border-border-strong',
        left: 'tw:inset-y-0 tw:left-0 tw:h-dvh tw:w-[min(480px,94vw)] tw:max-w-full tw:border-r tw:border-border-strong',
        top: 'tw:inset-x-0 tw:top-0 tw:max-h-[85dvh] tw:w-full tw:border-b tw:border-border-strong tw:rounded-b-lg',
        bottom:
          'tw:inset-x-0 tw:bottom-0 tw:max-h-[85dvh] tw:w-full tw:border-t tw:border-border-strong tw:rounded-t-lg tw:pb-[env(safe-area-inset-bottom)]',
      },
    },
    defaultVariants: {
      side: 'right',
    },
  });

  export type SheetSide = VariantProps<typeof sheetVariants>['side'];
</script>

<script lang="ts">
  import { Dialog as SheetPrimitive } from 'bits-ui';
  import type { Snippet } from 'svelte';
  import Icon from '$components/Icon.svelte';
  import { cn, type WithoutChildrenOrChild } from '$lib/utils';
  import { focusInitialDialogElement } from '../dialog/focus';
  import SheetOverlay from './sheet-overlay.svelte';

  let {
    ref = $bindable(null),
    class: className,
    side = 'right',
    portalProps,
    showCloseButton = true,
    closeLabel = 'Close',
    onOpenAutoFocus,
    children,
    ...restProps
  }: WithoutChildrenOrChild<SheetPrimitive.ContentProps> & {
    portalProps?: SheetPrimitive.PortalProps;
    side?: SheetSide;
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

<SheetPrimitive.Portal {...portalProps}>
  <SheetOverlay />
  <SheetPrimitive.Content
    bind:ref
    data-slot="sheet-content"
    data-side={side}
    tabindex={-1}
    onOpenAutoFocus={handleOpenAutoFocus}
    class={cn(sheetVariants({ side }), className)}
    {...restProps}
  >
    {@render children?.()}
    {#if showCloseButton}
      <SheetPrimitive.Close
        type="button"
        data-slot="sheet-close"
        aria-label={closeLabel}
        class="tw:absolute tw:top-sp-2-5 tw:right-sp-3 tw:inline-flex tw:h-ctl-sm tw:w-ctl-sm tw:cursor-pointer tw:items-center tw:justify-center tw:rounded-md tw:border tw:border-transparent tw:bg-transparent tw:text-muted-foreground tw:transition-colors tw:hover:bg-hover tw:hover:text-foreground tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:outline-offset-2 tw:focus-visible:outline-ring tw:disabled:pointer-events-none tw:disabled:opacity-50"
      >
        <Icon name="x" size={14} />
        <span class="tw:sr-only">{closeLabel}</span>
      </SheetPrimitive.Close>
    {/if}
  </SheetPrimitive.Content>
</SheetPrimitive.Portal>
