<script lang="ts">
  import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    sideOffset = 4,
    ...restProps
  }: DropdownMenuPrimitive.SubContentProps = $props();
</script>

<DropdownMenuPrimitive.SubContent
  bind:ref
  data-slot="dropdown-menu-sub-content"
  {sideOffset}
  class={cn(
    'z-50 min-w-[160px] overflow-hidden rounded-md border border-border bg-popover p-sp-1 text-popover-foreground shadow-popover outline-none',
    className,
  )}
  {...restProps}
/>
