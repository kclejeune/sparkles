<script lang="ts" module>
  import { tv, type VariantProps } from 'tailwind-variants';

  export const sheetVariants = tv({
    base: 'fixed z-50 flex flex-col overflow-hidden bg-surface text-foreground shadow-modal outline-none',
    variants: {
      side: {
        right:
          'inset-y-0 right-0 h-dvh w-[min(480px,94vw)] max-w-full border-l border-border-strong',
        left: 'inset-y-0 left-0 h-dvh w-[min(480px,94vw)] max-w-full border-r border-border-strong',
        top: 'inset-x-0 top-0 max-h-[85dvh] w-full border-b border-border-strong rounded-b-lg',
        bottom:
          'inset-x-0 bottom-0 max-h-[85dvh] w-full border-t border-border-strong rounded-t-lg pb-[env(safe-area-inset-bottom)]',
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
        data-slot="sheet-close"
        aria-label={closeLabel}
        class="absolute top-sp-2-5 right-sp-3 inline-flex h-ctl-sm w-ctl-sm cursor-pointer items-center justify-center rounded-md border border-transparent bg-transparent text-muted-foreground transition-colors hover:bg-hover hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-50"
      >
        <Icon name="x" size={14} />
        <span class="sr-only">{closeLabel}</span>
      </SheetPrimitive.Close>
    {/if}
  </SheetPrimitive.Content>
</SheetPrimitive.Portal>
