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
    'flex min-h-target cursor-pointer items-center gap-sp-2 rounded-sm px-sp-2 py-sp-1-5 text-base font-medium text-foreground outline-none select-none data-[disabled]:pointer-events-none data-[disabled]:opacity-50 data-[highlighted]:bg-hover data-[state=open]:bg-hover',
    inset && 'pl-7',
    className,
  )}
  {...restProps}
>
  {@render children?.()}
  <Icon name="chevron" size={14} class="ml-auto text-faint" />
</DropdownMenuPrimitive.SubTrigger>
