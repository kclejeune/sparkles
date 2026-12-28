<script lang="ts">
  import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    sideOffset = 4,
    loop = true,
    portalProps,
    children,
    ...restProps
  }: DropdownMenuPrimitive.ContentProps & {
    portalProps?: DropdownMenuPrimitive.PortalProps;
  } = $props();
</script>

<DropdownMenuPrimitive.Portal {...portalProps}>
  <DropdownMenuPrimitive.Content
    bind:ref
    data-slot="dropdown-menu-content"
    {sideOffset}
    {loop}
    class={cn(
      'tw:z-50 tw:max-h-[min(360px,calc(100dvh-2*var(--sp-4)))] tw:min-w-[180px] tw:max-w-[min(340px,calc(100vw-2*var(--gutter)))] tw:overflow-y-auto tw:rounded-md tw:border tw:border-border tw:bg-popover tw:p-sp-1 tw:text-popover-foreground tw:shadow-popover tw:outline-none',
      className,
    )}
    {...restProps}
  >
    {@render children?.()}
  </DropdownMenuPrimitive.Content>
</DropdownMenuPrimitive.Portal>
