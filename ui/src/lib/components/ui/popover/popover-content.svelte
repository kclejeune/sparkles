<script lang="ts">
  import { Popover as PopoverPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    sideOffset = 6,
    align = 'center',
    portalProps,
    children,
    ...restProps
  }: PopoverPrimitive.ContentProps & {
    portalProps?: PopoverPrimitive.PortalProps;
  } = $props();
</script>

<PopoverPrimitive.Portal {...portalProps}>
  <PopoverPrimitive.Content
    bind:ref
    data-slot="popover-content"
    {sideOffset}
    {align}
    class={cn(
      'tw:z-50 tw:w-72 tw:max-w-[calc(100vw-2*var(--gutter))] tw:rounded-lg tw:border tw:border-border tw:bg-popover tw:p-sp-3 tw:text-popover-foreground tw:shadow-popover tw:outline-none',
      className,
    )}
    {...restProps}
  >
    {@render children?.()}
  </PopoverPrimitive.Content>
</PopoverPrimitive.Portal>
