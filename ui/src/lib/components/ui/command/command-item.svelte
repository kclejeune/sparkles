<script lang="ts">
  import { Command as CommandPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    ...restProps
  }: CommandPrimitive.ItemProps = $props();
</script>

<CommandPrimitive.Item
  bind:ref
  data-slot="command-item"
  class={cn(
    'relative flex min-h-target cursor-pointer items-center gap-sp-2 rounded-sm px-sp-2 py-sp-1-5 text-base font-medium text-foreground outline-none select-none aria-selected:bg-hover aria-selected:text-foreground data-[disabled]:pointer-events-none data-[disabled]:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0',
    className,
  )}
  {...restProps}
/>
