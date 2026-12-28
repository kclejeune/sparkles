<script lang="ts">
  import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    inset = false,
    variant = 'default',
    ...restProps
  }: DropdownMenuPrimitive.ItemProps & {
    inset?: boolean;
    variant?: 'default' | 'destructive';
  } = $props();
</script>

<DropdownMenuPrimitive.Item
  bind:ref
  data-slot="dropdown-menu-item"
  data-inset={inset || undefined}
  data-variant={variant}
  class={cn(
    'tw:relative tw:flex tw:min-h-target tw:cursor-pointer tw:items-center tw:gap-sp-2 tw:rounded-sm tw:px-sp-2 tw:py-sp-1-5 tw:text-base tw:font-medium tw:text-foreground tw:outline-none tw:select-none tw:data-[disabled]:pointer-events-none tw:data-[disabled]:opacity-50 tw:data-[highlighted]:bg-hover tw:data-[variant=destructive]:text-danger tw:data-[variant=destructive]:data-[highlighted]:bg-danger-soft tw:[&_svg]:pointer-events-none tw:[&_svg]:shrink-0',
    inset && 'tw:pl-7',
    className,
  )}
  {...restProps}
/>
