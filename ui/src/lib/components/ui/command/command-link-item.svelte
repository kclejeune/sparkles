<script lang="ts">
  import { Command as CommandPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    ...restProps
  }: CommandPrimitive.LinkItemProps = $props();
</script>

<CommandPrimitive.LinkItem
  bind:ref
  data-slot="command-link-item"
  class={cn(
    'tw:relative tw:flex tw:min-h-target tw:cursor-pointer tw:items-center tw:gap-sp-2 tw:rounded-sm tw:px-sp-2 tw:py-sp-1-5 tw:text-base tw:font-medium tw:text-foreground tw:no-underline tw:outline-none tw:select-none tw:hover:no-underline tw:aria-selected:bg-hover tw:aria-selected:text-foreground tw:data-[disabled]:pointer-events-none tw:data-[disabled]:opacity-50 tw:[&_svg]:pointer-events-none tw:[&_svg]:shrink-0',
    className,
  )}
  {...restProps}
/>
