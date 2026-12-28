<script lang="ts">
  import { Tooltip as TooltipPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    sideOffset = 6,
    side = 'top',
    portalProps,
    children,
    ...restProps
  }: TooltipPrimitive.ContentProps & {
    portalProps?: TooltipPrimitive.PortalProps;
  } = $props();
</script>

<TooltipPrimitive.Portal {...portalProps}>
  <TooltipPrimitive.Content
    bind:ref
    data-slot="tooltip-content"
    {sideOffset}
    {side}
    class={cn(
      'tw:z-50 tw:w-fit tw:max-w-xs tw:rounded-sm tw:border tw:border-border-strong tw:bg-surface-3 tw:px-sp-2 tw:py-1 tw:text-xs tw:font-medium tw:text-foreground tw:shadow-popover',
      className,
    )}
    {...restProps}
  >
    {@render children?.()}
  </TooltipPrimitive.Content>
</TooltipPrimitive.Portal>
