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
      'z-50 max-h-[min(360px,calc(100dvh-2*var(--sp-4)))] min-w-[180px] max-w-[min(340px,calc(100vw-2*var(--gutter)))] overflow-y-auto rounded-md border border-border bg-popover p-sp-1 text-popover-foreground shadow-popover outline-none',
      className,
    )}
    {...restProps}
  >
    {@render children?.()}
  </DropdownMenuPrimitive.Content>
</DropdownMenuPrimitive.Portal>
