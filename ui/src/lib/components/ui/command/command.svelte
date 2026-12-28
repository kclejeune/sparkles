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
    'flex h-full w-full flex-col overflow-hidden rounded-lg bg-popover text-popover-foreground',
    className,
  )}
  {...restProps}
/>
