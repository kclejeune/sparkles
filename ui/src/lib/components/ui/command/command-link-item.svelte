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
    'relative flex min-h-target cursor-pointer items-center gap-sp-2 rounded-sm px-sp-2 py-sp-1-5 text-base font-medium text-foreground no-underline outline-none select-none hover:no-underline aria-selected:bg-hover aria-selected:text-foreground data-[disabled]:pointer-events-none data-[disabled]:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0',
    className,
  )}
  {...restProps}
/>
