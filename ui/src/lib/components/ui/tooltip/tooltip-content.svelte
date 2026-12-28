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
      'z-50 w-fit max-w-xs rounded-sm border border-border-strong bg-surface-3 px-sp-2 py-1 text-xs font-medium text-foreground shadow-popover',
      className,
    )}
    {...restProps}
  >
    {@render children?.()}
  </TooltipPrimitive.Content>
</TooltipPrimitive.Portal>
