<script lang="ts">
  import { Command as CommandPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    viewportRef = $bindable(null),
    viewportProps,
    children,
    ...restProps
  }: CommandPrimitive.ListProps & {
    viewportRef?: HTMLDivElement | null;
    viewportProps?: CommandPrimitive.ViewportProps;
  } = $props();
</script>

<CommandPrimitive.List
  bind:ref
  data-slot="command-list"
  class={cn(
    'tw:max-h-[320px] tw:scroll-py-1 tw:overflow-x-hidden tw:overflow-y-auto tw:p-sp-1',
    className,
  )}
  {...restProps}
>
  <CommandPrimitive.Viewport bind:ref={viewportRef} data-slot="command-viewport" {...viewportProps}>
    {@render children?.()}
  </CommandPrimitive.Viewport>
</CommandPrimitive.List>
