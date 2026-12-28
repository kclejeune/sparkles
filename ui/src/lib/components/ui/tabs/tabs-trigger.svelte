<script lang="ts">
  import { Tabs as TabsPrimitive } from 'bits-ui';
  import { cn } from '$lib/utils';

  let {
    ref = $bindable(null),
    class: className,
    ...restProps
  }: TabsPrimitive.TriggerProps = $props();
</script>

<TabsPrimitive.Trigger
  bind:ref
  data-slot="tabs-trigger"
  class={cn(
    'inline-flex h-[max(var(--target-size),calc(var(--ctl-h)+2px))] shrink-0 cursor-pointer items-center justify-center gap-sp-1-5 whitespace-nowrap border-b-2 border-transparent bg-transparent px-sp-3 text-base font-medium text-muted-foreground transition-colors hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring disabled:pointer-events-none disabled:opacity-50 data-[state=active]:border-primary data-[state=active]:text-foreground [[data-slot=tabs-list][data-variant=segmented]_&]:h-ctl-sm [[data-slot=tabs-list][data-variant=segmented]_&]:rounded-sm [[data-slot=tabs-list][data-variant=segmented]_&]:border-0 [[data-slot=tabs-list][data-variant=segmented]_&]:px-sp-2 [[data-slot=tabs-list][data-variant=segmented]_&]:text-sm [[data-slot=tabs-list][data-variant=segmented]_&]:data-[state=active]:bg-surface [[data-slot=tabs-list][data-variant=segmented]_&]:data-[state=active]:text-foreground [[data-slot=tabs-list][data-variant=segmented]_&]:data-[state=active]:shadow-xs',
    className,
  )}
  {...restProps}
/>
