<script lang="ts">
  import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';
  import Icon from '$components/Icon.svelte';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    inset = false,
    children,
    ...restProps
  }: DropdownMenuPrimitive.SubTriggerProps & {
    inset?: boolean;
  } = $props();
</script>

<DropdownMenuPrimitive.SubTrigger
  bind:ref
  data-slot="dropdown-menu-sub-trigger"
  data-inset={inset || undefined}
  class={cn(
    'tw:flex tw:min-h-target tw:cursor-pointer tw:items-center tw:gap-sp-2 tw:rounded-sm tw:px-sp-2 tw:py-sp-1-5 tw:text-base tw:font-medium tw:text-foreground tw:outline-none tw:select-none tw:data-[disabled]:pointer-events-none tw:data-[disabled]:opacity-50 tw:data-[highlighted]:bg-hover tw:data-[state=open]:bg-hover',
    inset && 'tw:pl-7',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
  <Icon name="chevron" size={14} class="tw:ml-auto tw:text-faint" />
</DropdownMenuPrimitive.SubTrigger>
