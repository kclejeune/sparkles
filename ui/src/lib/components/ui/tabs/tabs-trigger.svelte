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
    'tw:inline-flex tw:h-[max(var(--target-size),calc(var(--ctl-h)+2px))] tw:shrink-0 tw:cursor-pointer tw:items-center tw:justify-center tw:gap-sp-1-5 tw:whitespace-nowrap tw:border-b-2 tw:border-transparent tw:bg-transparent tw:px-sp-3 tw:text-base tw:font-medium tw:text-muted-foreground tw:transition-colors tw:hover:text-foreground tw:focus-visible:outline-solid tw:focus-visible:outline-2 tw:focus-visible:-outline-offset-2 tw:focus-visible:outline-ring tw:disabled:pointer-events-none tw:disabled:opacity-50 tw:data-[state=active]:border-primary tw:data-[state=active]:text-foreground tw:[[data-slot=tabs-list][data-variant=segmented]_&]:h-ctl-sm tw:[[data-slot=tabs-list][data-variant=segmented]_&]:rounded-sm tw:[[data-slot=tabs-list][data-variant=segmented]_&]:border-0 tw:[[data-slot=tabs-list][data-variant=segmented]_&]:px-sp-2 tw:[[data-slot=tabs-list][data-variant=segmented]_&]:text-sm tw:[[data-slot=tabs-list][data-variant=segmented]_&]:data-[state=active]:bg-surface tw:[[data-slot=tabs-list][data-variant=segmented]_&]:data-[state=active]:text-foreground tw:[[data-slot=tabs-list][data-variant=segmented]_&]:data-[state=active]:shadow-xs',
    className,
  )}
  {...restProps}
/>
