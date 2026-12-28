<script lang="ts">
  import { Command as CommandPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    value = $bindable(''),
    class: className,
    loop = true,
    ...restProps
  }: CommandPrimitive.RootProps = $props();
</script>

<CommandPrimitive.Root
  bind:ref
  bind:value
  {loop}
  data-slot="command"
  class={cn(
    'tw:flex tw:h-full tw:w-full tw:flex-col tw:overflow-hidden tw:rounded-lg tw:bg-popover tw:text-popover-foreground',
    className,
  )}
  {...restProps}
/>
