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
    'tw:z-50 tw:min-w-[160px] tw:overflow-hidden tw:rounded-md tw:border tw:border-border tw:bg-popover tw:p-sp-1 tw:text-popover-foreground tw:shadow-popover tw:outline-none',
    className,
  )}
  {...restProps}
/>
